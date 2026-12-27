//! Where the pixels of a pulled piece go: its lattice, bent, as copies of blocks of the piece.
//!
//! Each square of the lattice is two triangles, which carry the piece's pixels along. For the corners
//! of small blocks of the image this finds how far the pixel there has come, and then joins blocks
//! that came equally far. Where the piece is hardly bent the copies are large, and along its edge as
//! fine as a pixel, so there are few of them and the edge stays clean.
use super::{lattice::{long, Field}, piece::Piece, Clip};

/// The side of the smallest blocks looked at, and how many times they are joined by fours.
pub const BLOCK: i32 = 4;
const JOINS: usize = 4;
/// How far outside a triangle at the lattice's edge the corner of a block still counts, in pixels: as
/// far as a block reaches. A pixel counts only this far outside.
const PAST: f32 = 6.0;
const HAIR: f32 = 0.3;
/// How far a pixel at the piece's edge may lie from where it belongs, and more than this between a
/// block's corners is a fold.
const EDGE: f32 = 0.75;
const FOLD: f32 = 24.0;
/// The copies that a frame aims to stay under, since each takes about two microseconds, and how far a
/// pixel inside may lie from where it belongs, at least and at most.
const COPIES: usize = 3_500;
const FINE: f32 = 1.0;
const COARSE: f32 = 8.0;

/// A copy: the rectangle of the image, and the place of the image it takes its pixels from.
pub type Copy = (Clip, (i32, i32));

/// The least and the most that the pixels of a block have come, across and down, and 1 where some of
/// them lie outside the lattice; the least is more than the most where it does not reach.
type Range = [f32; 5];
const NOTHING: Range = [f32::MAX, f32::MAX, f32::MIN, f32::MIN, 1.0];
/// How far the pixel at a place has come, and how well a triangle covers that.
type Place = ([f32; 2], f32);
const NOWHERE: Place = ([0.0; 2], f32::MIN);
fn middle(a: Place, b: Place) -> Place { ([(a.0[0] + b.0[0]) / 2.0, (a.0[1] + b.0[1]) / 2.0], 1.0) }
fn join(a: Range, b: Range) -> Range { [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3]), a[4].max(b[4])] }

/// A triangle of the lattice, as it is bent.
struct Triangle {
    at: [[f32; 2]; 3],
    /// How far each of its corners has come.
    off: [[f32; 2]; 3],
    twice: f32,
    /// How much of each corner's share makes a pixel outside the side across from it.
    sides: [f32; 3],
}
fn cross(p: [f32; 2], q: [f32; 2], r: [f32; 2]) -> f32 { (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]) }
impl Triangle {
    fn new(at: [[f32; 2]; 3], off: [[f32; 2]; 3]) -> Self {
        let twice = cross(at[0], at[1], at[2]);
        let side = |p: [f32; 2], q: [f32; 2]| long([p[0] - q[0], p[1] - q[1]]) / twice.abs();
        Self { at, off, twice, sides: [side(at[1], at[2]), side(at[2], at[0]), side(at[0], at[1])] }
    }
    /// Take the place `p` for this triangle if it covers it better than what does so far: by 1 and
    /// more, or less the pixels that it misses, which are at most `past`.
    fn cover(&self, p: [f32; 2], past: f32, best: &mut Place, holds: impl Fn([f32; 2]) -> bool) {
        let [a, b, c] = self.at;
        let share = [cross(b, c, p) / self.twice, cross(c, a, p) / self.twice, cross(a, b, p) / self.twice];
        let inside = (0..3).map(|k| share[k] / self.sides[k]).fold(f32::MAX, f32::min);
        if inside < -past - 0.01 { return; }
        // One beside the triangle has come as far as the nearest place in it.
        let share = share.map(|s| s.max(0.0));
        let all: f32 = share.iter().sum();
        let d: [f32; 2] = core::array::from_fn(|k| (0..3).map(|n| share[n] * self.off[n][k]).sum::<f32>() / all);
        // Of two that lie there, the one that was pulled farther is on top.
        let score = if inside >= -0.01 { 1.0 + long(d) } else { inside };
        // Where the piece is folded, what is beside it does not hide it.
        if score > best.1 && (best.1 == f32::MIN || holds([p[0] - d[0], p[1] - d[1]])) { *best = (d, score); }
    }
    /// The first and the last of the lines, `BLOCK` pixels apart, that lie in it or up to `past` beside
    /// it, of `n` across or down, by `k`.
    fn lines(&self, k: usize, past: f32, n: usize) -> std::ops::Range<usize> {
        let of = |f: fn(f32, f32) -> f32| f(f(self.at[0][k], self.at[1][k]), self.at[2][k]);
        let (least, most) = (((of(f32::min) - past) / BLOCK as f32).ceil(), ((of(f32::max) + past) / BLOCK as f32).floor());
        least.max(0.0) as usize..(most + 1.0).clamp(0.0, n as f32) as usize
    }
}

/// Join the copies that lie beside each other and came equally far. What is pulled one way did so across that way, in long
/// and narrow parts.
fn side_by_side(mut copies: Vec<Copy>) -> Vec<Copy> {
    let way = |(r, from): &Copy| (from.0 - r.x, from.1 - r.y);
    copies.sort_unstable_by_key(|(r, _)| (r.x, r.w, r.y));
    copies.dedup_by(|next, last| { let same = (last.0.x, last.0.w, last.0.y + last.0.h) == (next.0.x, next.0.w, next.0.y) && way(last) == way(next); if same { last.0.h += next.0.h; } same });
    copies.sort_unstable_by_key(|(r, _)| (r.y, r.h, r.x));
    copies.dedup_by(|next, last| { let same = (last.0.y, last.0.h, last.0.x + last.0.w) == (next.0.y, next.0.h, next.0.x) && way(last) == way(next); if same { last.0.w += next.0.w; } same });
    copies
}

pub struct Bend {
    /// How far a pixel inside the piece may lie from where it belongs, as the last frame left it.
    loose: f32,
    triangles: Vec<Triangle>,
    corners: Vec<Place>,
    ranges: Vec<Vec<Range>>,
    /// At a fold and at the lattice's edge the corners of a block say too little. Such a block has its
    /// number here, by which `pixels` has each of its pixels, looked up in the triangles.
    exact: Vec<u32>,
    pixels: Vec<[Place; (BLOCK * BLOCK) as usize]>,
}
const COARSELY: u32 = u32::MAX;
impl Default for Bend { fn default() -> Self { Self { loose: FINE, triangles: Vec::new(), corners: Vec::new(), ranges: Vec::new(), exact: Vec::new(), pixels: Vec::new() } } }
impl Bend {
    /// The copies that draw a piece as its lattice bends it, in the part `region` of the image, whose
    /// sides are multiples of `BLOCK`. No two of them overlap.
    pub fn copies(&mut self, piece: &Piece, lattice: &Field, region: Clip) -> Vec<Copy> {
        let (w, h) = ((region.w / BLOCK) as usize, (region.h / BLOCK) as usize);
        self.find(lattice, region, w + 1, h + 1);
        side_by_side(self.join(region, (w, h), Some(piece)))
    }
    /// The copies that draw what fills all of a part of the image and flows inside it: `at` says how far what is at a place
    /// has come.
    pub fn flows(&mut self, region: Clip, at: impl Fn([f32; 2]) -> [f32; 2]) -> Vec<Copy> {
        let (w, h) = ((region.w / BLOCK) as usize, (region.h / BLOCK) as usize);
        self.triangles.clear();
        self.corners.clear();
        self.corners.resize((w + 1) * (h + 1), NOWHERE);
        // At every second corner, and between them the middle.
        let far = |i: usize| i as f32 * BLOCK as f32;
        for y in (0..=h).step_by(2).chain((h % 2 == 1).then_some(h)) {
            for x in (0..=w).step_by(2).chain((w % 2 == 1).then_some(w)) { self.corners[y * (w + 1) + x] = (at([region.x as f32 + far(x), region.y as f32 + far(y)]), 1.0); }
            for x in (1..w).step_by(2) { self.corners[y * (w + 1) + x] = middle(self.corners[y * (w + 1) + x - 1], self.corners[y * (w + 1) + x + 1]); }
        }
        for y in (1..h).step_by(2) { for x in 0..=w { self.corners[y * (w + 1) + x] = middle(self.corners[(y - 1) * (w + 1) + x], self.corners[(y + 1) * (w + 1) + x]); } }
        side_by_side(self.join(region, (w, h), None))
    }
    /// Join the blocks of which the corners are known to copies.
    fn join(&mut self, region: Clip, (w, h): (usize, usize), piece: Option<&Piece>) -> Vec<Copy> {
        self.ranges.resize_with(JOINS + 1, Vec::new);
        let of = |corners: &[Place], i: usize| {
            let (d, seen) = corners[i];
            if seen == f32::MIN { NOTHING } else { [d[0], d[1], d[0], d[1], if seen < 0.0 { 1.0 } else { 0.0 }] }
        };
        self.ranges[0].clear();
        self.ranges[0].extend((0..w * h).map(|i| {
            let i = i / w * (w + 1) + i % w;
            [i, i + 1, i + w + 1, i + w + 2].into_iter().map(|i| of(&self.corners, i)).reduce(join).unwrap_or(NOTHING)
        }));
        self.exact.clear();
        if let Some(piece) = piece { self.look(piece, region, w, h); }
        let mut sizes = vec![(w, h)];
        for level in 1..=JOINS {
            let (pw, ph) = sizes[level - 1];
            let (nw, nh) = (pw.div_ceil(2), ph.div_ceil(2));
            let (below, here) = self.ranges.split_at_mut(level);
            let below = &below[level - 1];
            here[0].clear();
            here[0].extend((0..nw * nh).map(|i| {
                let (x, y) = (i % nw * 2, i / nw * 2);
                [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)].into_iter().filter(|&(x, y)| x < pw && y < ph).map(|(x, y)| below[y * pw + x]).reduce(join).unwrap_or(NOTHING)
            }));
            sizes.push((nw, nh));
        }
        let mut out = Vec::new();
        for i in 0..sizes[JOINS].0 * sizes[JOINS].1 { self.block(piece, region, &sizes, JOINS, i, &mut out); }
        // A piece that needs more copies than a frame should have is drawn a little more roughly.
        if out.len() > COPIES { self.loose = (self.loose * 1.4).min(COARSE); } else if out.len() < COPIES / 2 { self.loose = (self.loose / 1.2).max(FINE); }
        out
    }
    /// Find how far the pixels at the blocks' corners have come.
    fn find(&mut self, lattice: &Field, region: Clip, w: usize, h: usize) {
        self.corners.clear();
        self.corners.resize(w * h, NOWHERE);
        self.triangles.clear();
        for &(i, edge) in &lattice.squares {
            let at = [i, i + 1, i + lattice.across + 1, i + lattice.across];
            let off = at.map(|i| lattice.off[i]);
            let to: [[f32; 2]; 4] = core::array::from_fn(|k| { let p = lattice.place(at[k]); [p[0] + off[k][0] - region.x as f32, p[1] + off[k][1] - region.y as f32] });
            let past = if edge { PAST } else { 0.0 };
            for [a, b, c] in [[0, 1, 2], [0, 2, 3]] {
                let triangle = Triangle::new([to[a], to[b], to[c]], [off[a], off[b], off[c]]);
                // One that is folded over lies under those beside it.
                if triangle.twice < 0.01 { continue; }
                for y in triangle.lines(1, past, h) {
                    for x in triangle.lines(0, past, w) {
                        triangle.cover([(x as i32 * BLOCK) as f32, (y as i32 * BLOCK) as f32], past, &mut self.corners[y * w + x], |_| true);
                    }
                }
                self.triangles.push(triangle);
            }
        }
    }
    /// Look up every pixel of the blocks that need it.
    fn look(&mut self, piece: &Piece, region: Clip, w: usize, h: usize) {
        self.pixels.clear();
        self.exact.clear();
        for r in &self.ranges[0] {
            let needs = r[0] <= r[2] && (r[4] > 0.0 || (r[2] - r[0]).max(r[3] - r[1]) > FOLD);
            self.exact.push(if needs { self.pixels.len() as u32 } else { COARSELY });
            if needs { self.pixels.push([NOWHERE; (BLOCK * BLOCK) as usize]); }
        }
        for triangle in &self.triangles {
            // A block that it touches has its first line up to a block's side before it.
            for y in triangle.lines(1, BLOCK as f32, h) {
                for x in triangle.lines(0, BLOCK as f32, w) {
                    let Some(pixels) = self.pixels.get_mut(self.exact[y * w + x] as usize) else { continue };
                    for (i, best) in pixels.iter_mut().enumerate() {
                        let middle = |block: usize, i: usize| (block as i32 * BLOCK) as f32 + i as f32 + 0.5;
                        triangle.cover([middle(x, i % BLOCK as usize), middle(y, i / BLOCK as usize)], HAIR, best, |[x, y]| piece.count(Clip::new(region.x + x.floor() as i32, region.y + y.floor() as i32, 1, 1)) > 0);
                    }
                }
            }
        }
    }
    fn block(&self, piece: Option<&Piece>, region: Clip, sizes: &[(usize, usize)], level: usize, i: usize, out: &mut Vec<Copy>) {
        let range = self.ranges[level][i];
        if range[0] > range[2] { return; }
        let (w, _) = sizes[level];
        let (x, y, side) = (i % w, i / w, BLOCK << level);
        let rect = Clip::new(region.x + x as i32 * side, region.y + y as i32 * side, side.min(region.w - x as i32 * side), side.min(region.h - y as i32 * side));
        // Where its pixels can come from.
        let (x0, y0) = ((rect.x as f32 - range[2]).floor() as i32 - 1, (rect.y as f32 - range[3]).floor() as i32 - 1);
        let (x1, y1) = (((rect.x + rect.w) as f32 - range[0]).ceil() as i32 + 1, ((rect.y + rect.h) as f32 - range[1]).ceil() as i32 + 1);
        let from = Clip::new(x0, y0, x1 - x0, y1 - y0);
        let count = piece.map(|piece| piece.count(from));
        if count == Some(0) { return; }
        let inside = count.is_none_or(|count| i64::from(count) == i64::from(from.w) * i64::from(from.h));
        let apart = (range[2] - range[0]).max(range[3] - range[1]);
        if range[4] == 0.0 && apart <= if inside { self.loose } else { EDGE } {
            let by = |a: f32, b: f32| ((a + b) / 2.0).round() as i32;
            out.push((rect, (rect.x - by(range[0], range[2]), rect.y - by(range[1], range[3]))));
        } else if level > 0 {
            let (pw, ph) = sizes[level - 1];
            for (x, y) in [(2 * x, 2 * y), (2 * x + 1, 2 * y), (2 * x, 2 * y + 1), (2 * x + 1, 2 * y + 1)] {
                if x < pw && y < ph { self.block(piece, region, sizes, level - 1, y * pw + x, out); }
            }
        } else {
            self.pixels(piece, rect, i, if inside { 2 } else { 1 }, (sizes[0].0, out));
        }
    }
    /// The copies of the `i`th of the smallest blocks, of which `w` lie in a row, each `side` pixels high.
    fn pixels(&self, piece: Option<&Piece>, rect: Clip, i: usize, side: usize, (w, out): (usize, &mut Vec<Copy>)) {
        let first = i / w * (w + 1) + i % w;
        let corners = [first, first + 1, first + w + 1, first + w + 2].map(|i| self.corners[i].0);
        let exact = self.exact.get(i).and_then(|&i| self.pixels.get(i as usize));
        let shows = |r: &Clip, f: &(i32, i32)| piece.is_none_or(|piece| piece.count(Clip::new(f.0, f.1, r.w, r.h)) > 0);
        let side = if exact.is_some() { 1 } else { side };
        for y in (0..BLOCK).step_by(side) {
            let mut last: Option<Copy> = None;
            for x in (0..BLOCK).step_by(side) {
                let by = if let Some(pixels) = exact {
                    let (by, seen) = pixels[(y * BLOCK + x) as usize];
                    if seen == f32::MIN { continue; }
                    by
                } else {
                    let middle = |v: i32| (v as f32 + side as f32 / 2.0) / BLOCK as f32;
                    let (fx, fy) = (middle(x), middle(y));
                    core::array::from_fn(|k| (corners[0][k] * (1.0 - fx) + corners[1][k] * fx) * (1.0 - fy) + (corners[2][k] * (1.0 - fx) + corners[3][k] * fx) * fy)
                };
                let by: [i32; 2] = by.map(|v| v.round() as i32);
                let at = Clip::new(rect.x + x, rect.y + y, side as i32, side as i32);
                let from = (at.x - by[0], at.y - by[1]);
                match &mut last {
                    Some((r, f)) if (f.0 + r.w, f.1) == from && r.x + r.w == at.x => r.w += at.w,
                    _ => {
                        out.extend(last.filter(|(r, f)| shows(r, f)));
                        last = Some((at, from));
                    }
                }
            }
            out.extend(last.filter(|(r, f)| shows(r, f)));
        }
    }
}
