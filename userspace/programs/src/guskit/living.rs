//! What moves, on the screen: the materials' tiles as GPU pictures, and the parts of the window
//! that they fill.
//!
//! A frame copies the tile of its moment into the parts, on the GPU. The CPU computes a tile only
//! the first time around its loop, and finds the parts again only when the canvas changes. While
//! nothing moves there is no tile, no part, and no time at which anything is due.
use super::{canvas::{materials::{self, FRAMES, FRAME_MS}, textures::Paint, Canvas, Run}, libgfx, shapes, union, Clip, Color, Surface};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// A material, and the color it was painted with.
pub type Kind = (u8, [u8; 3]);
/// The colors of materials that move at once; an area of one more keeps its plain color.
const KINDS: usize = 24;
/// The pixels of tiles that keep a whole loop: 64 MiB of them. A tile beyond that keeps one moment,
/// which it draws again for each frame.
const KEPT: usize = 16 << 20;
/// The pieces of a material that a frame copies one by one. One in more of them, as under a scribble
/// of crayon, is copied whole, and then the still pixels on it through a veil.
const PIECES: usize = 256;
/// The materials that may have a veil, each a picture as large as the canvas.
const VEILS: usize = 4;
/// The moments beside each other in a tile's picture.
const ACROSS: usize = 16;

/// Put `runs` that lie on each other together: a filled rectangle is one part however high it is.
pub fn parts(runs: impl IntoIterator<Item = Run>) -> Vec<(Kind, Vec<Clip>)> {
    let mut all: Vec<(Kind, Vec<Clip>)> = Vec::new();
    // The parts that the row before ended with, and those of this one, by their place in `all`.
    let (mut above, mut here): (Vec<(usize, usize)>, Vec<(usize, usize)>) = Default::default();
    let (mut row, mut next) = (usize::MAX, 0);
    for run in runs {
        if run.y != row {
            above = if row.wrapping_add(1) == run.y { std::mem::take(&mut here) } else { Vec::new() };
            here.clear();
            (row, next) = (run.y, 0);
        }
        let kind = (run.material, run.color);
        let (x, y, w) = (run.x as i32, run.y as i32, run.width as i32);
        while next < above.len() && { let (k, i) = above[next]; all[k].1[i].x < x } { next += 1; }
        if let Some(&(k, i)) = above.get(next) {
            let (of, part) = (all[k].0, &mut all[k].1[i]);
            if of == kind && (part.x, part.w) == (x, w) {
                part.h += 1;
                here.push((k, i));
                continue;
            }
        }
        let k = all.iter().position(|(of, _)| *of == kind).unwrap_or_else(|| { all.push((kind, Vec::new())); all.len() - 1 });
        all[k].1.push(Clip::new(x, y, w, 1));
        here.push((k, all[k].1.len() - 1));
    }
    all
}
/// At most `most` rectangles that cover `rects`, those joined that add the least to what they cover.
pub fn cover(mut rects: Vec<Clip>, most: usize) -> Vec<Clip> {
    rects.retain(|r| !r.is_empty());
    let size = |r: Clip| i64::from(r.w) * i64::from(r.h);
    // Few enough to compare each with each.
    while rects.len() > 64 {
        rects = rects.chunks(2).filter_map(|two| two.iter().copied().reduce(union)).collect();
    }
    loop {
        let pairs = (0..rects.len()).flat_map(|i| (0..i).map(move |j| (i, j)));
        let Some((added, i, j)) = pairs.map(|(i, j)| (size(union(rects[i], rects[j])) - size(rects[i]) - size(rects[j]), i, j)).min() else { return rects };
        if added > 0 && rects.len() <= most { return rects; }
        let one = rects.swap_remove(i);
        rects[j] = union(rects[j], one);
    }
}

/// Gathers a picture's rectangles by color, and draws each color's at once. They do not overlap, so
/// their order does not show.
#[derive(Default)]
pub struct Fills { colors: Vec<([u8; 3], Vec<Clip>)>, last: usize }
impl Fills {
    pub fn add(&mut self, fb: &mut Surface, rect: Clip, color: [u8; 3]) {
        if self.colors.get(self.last).is_none_or(|(c, _)| *c != color) {
            self.last = self.colors.iter().position(|(c, _)| *c == color).unwrap_or_else(|| {
                if self.colors.len() == 64 { self.draw(fb); }
                self.colors.push((color, Vec::new()));
                self.colors.len() - 1
            });
        }
        self.colors[self.last].1.push(rect);
    }
    pub fn draw(&mut self, fb: &mut Surface) {
        for (c, rects) in self.colors.drain(..) { shapes::fill_rects(fb, &rects, Color::rgb(c[0], c[1], c[2])); }
        self.last = 0;
    }
}

/// A tile's picture: a grid of the moments it keeps.
struct Tile {
    surface: Surface,
    side: usize,
    /// The moment that each place in the grid holds.
    holds: Vec<Option<u32>>,
}
impl Tile {
    fn new(side: usize, moments: usize) -> Result<Self, String> {
        let surface = Surface::new(side * moments.min(ACROSS), side * moments.div_ceil(ACROSS), libgfx::surface::Format::BGRX)
            .map_err(|e| format!("material surface: {e}"))?;
        Ok(Self { surface, side, holds: vec![None; moments] })
    }
    /// Where a moment has its place in the grid.
    fn place(&self, frame: u32) -> (usize, i32, i32) {
        let i = frame as usize % self.holds.len();
        (i, (i % ACROSS * self.side) as i32, (i / ACROSS * self.side) as i32)
    }
    fn pixels(&self) -> usize { self.side * self.side * self.holds.len() }
}

/// A still texture over a part of the canvas, for a shape that is being drawn with it: dragging the
/// shape larger computes only the pixels that it did not have yet.
struct Wall { paint: Paint, surface: Surface, done: Clip }

/// The canvas's parts that move, as they were found on it.
struct Found {
    canvas: Canvas,
    parts: Vec<(Kind, Vec<Clip>)>,
    areas: Vec<Clip>,
    /// For the first of `parts`, those in many pieces.
    veiled: Vec<Veiled>,
}
/// A material that a frame draws over `areas`, and then all else that lies there: the still pixels
/// from its veil, and `again` the pieces of what was drawn before it.
struct Veiled { areas: Vec<Clip>, again: Vec<(Kind, Vec<Clip>)>, drawn: bool }
impl Veiled {
    fn all(parts: &[(Kind, Vec<Clip>)]) -> Vec<Self> {
        let many = parts.iter().take(VEILS).take_while(|(_, of)| of.len() > PIECES).count();
        (0..many).map(|i| {
            let areas = cover(parts[i].1.clone(), 3);
            let within = |of: &[Clip]| of.iter().flat_map(|r| areas.iter().map(|a| overlap(*r, *a))).filter(|r| !r.is_empty()).collect::<Vec<_>>();
            let again = parts[..i].iter().map(|(kind, of)| (*kind, within(of))).filter(|(_, of)| !of.is_empty()).collect();
            Self { areas, again, drawn: false }
        }).collect()
    }
}
fn overlap(a: Clip, b: Clip) -> Clip {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Clip::new(x, y, (a.x + a.w).min(b.x + b.w) - x, (a.y + a.h).min(b.y + b.h) - y)
}

#[derive(Default)]
pub struct Living {
    start: Option<Instant>,
    /// The moment the window shows.
    frame: u32,
    makers: BTreeMap<u8, materials::Tile>,
    tiles: BTreeMap<Kind, Tile>,
    walls: Vec<Wall>,
    found: Option<Found>,
    /// The canvas's still pixels, transparent where a material in many pieces moves.
    veils: Vec<Surface>,
    /// The parts of the window that the next frame draws, if not only the app's damage.
    pub frames: Vec<Clip>,
    /// Whether the window was out of sight, and when that was read.
    away: Option<(Instant, bool)>,
}
impl Living {
    fn moment(&self, now: Instant) -> u64 { self.start.map_or(0, |start| now.duration_since(start).as_millis() as u64 / FRAME_MS) }
    /// Whether the window shows another moment than it is now.
    pub fn due(&self, now: Instant) -> bool { self.start.is_none() || self.moment(now) % u64::from(FRAMES) != u64::from(self.frame) }
    pub fn is_away(&self) -> bool { self.away.is_some_and(|(_, away)| away) }
    /// How long until the next moment.
    pub fn wake(&self, now: Instant) -> Duration {
        self.start.map_or(Duration::ZERO, |start| (start + Duration::from_millis((self.moment(now) + 1) * FRAME_MS)).saturating_duration_since(now))
    }
    /// Go on to the moment that it is now. Returns whether that is another than the window shows.
    pub fn advance(&mut self, now: Instant) -> bool {
        self.start.get_or_insert(now);
        let frame = (self.moment(now) % u64::from(FRAMES)) as u32;
        std::mem::replace(&mut self.frame, frame) != frame
    }
    pub fn frame(&self) -> u32 { self.frame }
    /// Whether the window is out of sight, by `look`, which is asked a few times each second.
    pub fn away(&mut self, now: Instant, look: impl FnOnce() -> bool) -> bool {
        const FOR: Duration = Duration::from_millis(250);
        let known = self.away.filter(|(at, _)| now.duration_since(*at) < FOR);
        self.away.insert(known.unwrap_or_else(|| (now, look()))).1
    }
    /// The parts of the canvas that move, few and roughly.
    pub fn areas(&self) -> &[Clip] { self.found.as_ref().map_or(&[], |found| &found.areas) }

    /// Find what moves on the canvas, if it is not the one looked at last. Returns whether there is
    /// anything.
    pub fn follow(&mut self, canvas: &Canvas) -> bool {
        if canvas.materials().is_none() {
            self.found = None;
            self.veils.clear();
            return false;
        }
        if self.found.as_ref().is_none_or(|found| !found.canvas.is(canvas)) {
            let mut runs = Vec::new();
            canvas.living_runs(|run| runs.push(run));
            let mut parts = parts(runs);
            let size = |of: &[Clip]| of.iter().map(|r| i64::from(r.w) * i64::from(r.h)).sum::<i64>();
            parts.sort_by_cached_key(|(_, of)| -size(of));
            parts.truncate(KINDS);
            let areas = cover(parts.iter().flat_map(|(_, of)| of.iter().copied()).collect(), 3);
            parts.sort_by_key(|(_, of)| of.len() <= PIECES);
            let veiled = Veiled::all(&parts);
            self.veils.truncate(veiled.len());
            self.found = Some(Found { canvas: canvas.clone(), parts, areas, veiled });
        }
        true
    }
    /// Draw this moment of the kinds on the canvas into its own picture.
    pub fn draw_canvas(&mut self, picture: &mut Surface) -> Result<(), String> {
        let Some(mut found) = self.found.take() else { return Ok(()) };
        self.tiles.retain(|kind, tile| tile.holds.len() == 1 || found.parts.iter().any(|(of, _)| of == kind));
        let ready = found.parts.iter().try_for_each(|(kind, _)| self.prepare(*kind, true));
        let ready = ready.and_then(|()| self.draw_veils(&mut found, picture));
        picture.batch(|fb| for (i, (kind, parts)) in found.parts.iter().enumerate() {
            let (Some(veiled), Some(veil)) = (found.veiled.get(i), self.veils.get(i)) else {
                self.draw(fb, *kind, parts, (0, 0), 1);
                continue;
            };
            self.draw(fb, *kind, &veiled.areas, (0, 0), 1);
            for area in &veiled.areas {
                fb.push_clip(*area);
                libgfx::blit::blit_over(fb, veil, 0, 0);
                fb.pop_clip();
            }
            for (kind, parts) in &veiled.again { self.draw(fb, *kind, parts, (0, 0), 1); }
        });
        self.found = Some(found);
        ready
    }
    /// Draw the veils that the canvas does not have yet, from its picture.
    fn draw_veils(&mut self, found: &mut Found, picture: &Surface) -> Result<(), String> {
        for (i, veiled) in found.veiled.iter_mut().enumerate().filter(|(_, veiled)| !veiled.drawn) {
            let size = (picture.width(), picture.height());
            if self.veils.get(i).is_none_or(|veil| (veil.width(), veil.height()) != size) {
                self.veils.truncate(i);
                self.veils.push(Surface::new(size.0, size.1, libgfx::surface::Format::BGRA_PREMULTIPLIED).map_err(|e| format!("veil surface: {e}"))?);
            }
            self.veils[i].batch(|fb| {
                libgfx::blit::blit(fb, picture, 0, 0);
                shapes::clear_rects(fb, &found.parts[i].1);
            });
            veiled.drawn = true;
        }
        Ok(())
    }
    /// Drop the tiles of all but these kinds and the canvas's.
    pub fn keep(&mut self, kinds: &[Kind]) {
        let found = self.found.as_ref();
        self.tiles.retain(|kind, _| kinds.contains(kind) || found.is_some_and(|f| f.parts.iter().any(|(of, _)| of == kind)));
        if self.tiles.is_empty() { self.makers.clear(); }
    }
    /// Have the tile of this moment ready to draw, with room for its `whole` loop if that is worth it.
    pub fn prepare(&mut self, kind: Kind, whole: bool) -> Result<(), String> {
        let Some(material) = materials::of(kind.0) else { return Ok(()) };
        let side = material.side as usize;
        let kept: usize = self.tiles.values().filter(|tile| tile.holds.len() > 1).map(Tile::pixels).sum();
        let moments = if whole && kept + side * side * FRAMES as usize <= KEPT { FRAMES as usize } else { 1 };
        if self.tiles.get(&kind).is_none_or(|tile| tile.holds.len() < moments) { self.tiles.insert(kind, Tile::new(side, moments)?); }
        let Some(tile) = self.tiles.get_mut(&kind) else { return Ok(()) };
        let (place, x, y) = tile.place(self.frame);
        if tile.holds[place] == Some(self.frame) { return Ok(()); }
        let levels = self.makers.entry(kind.0).or_insert_with(|| material.tile())(self.frame);
        let mut rects = vec![Vec::new(); material.levels()];
        for (row, levels) in levels.chunks_exact(side).enumerate() {
            let mut from = 0;
            for run in levels.chunk_by(|a, b| a == b) {
                rects[usize::from(run[0])].push(Clip::new(x + from, y + row as i32, run.len() as i32, 1));
                from += run.len() as i32;
            }
        }
        tile.surface.batch(|fb| for (level, rects) in rects.iter().enumerate() {
            let c = material.shade(level as u8, kind.1);
            shapes::fill_rects(fb, rects, Color::rgb(c[0], c[1], c[2]));
        });
        tile.holds[place] = Some(self.frame);
        Ok(())
    }
    /// Draw a prepared kind into `parts` of the canvas, whose first pixel is at `origin`, `scale`
    /// pixels for each.
    pub fn draw(&self, fb: &mut Surface, kind: Kind, parts: &[Clip], origin: (i32, i32), scale: i32) {
        let Some(tile) = self.tiles.get(&kind) else { return };
        let (_, x, y) = tile.place(self.frame);
        let side = tile.side as i32;
        let mut copies = Vec::with_capacity(parts.len());
        for part in parts {
            // The tile lies side by side from the canvas's first pixel on.
            let mut top = part.y;
            while top < part.y + part.h {
                let bottom = ((top.div_euclid(side) + 1) * side).min(part.y + part.h);
                let mut left = part.x;
                while left < part.x + part.w {
                    let right = ((left.div_euclid(side) + 1) * side).min(part.x + part.w);
                    let at = Clip::new(origin.0 + left * scale, origin.1 + top * scale, (right - left) * scale, (bottom - top) * scale);
                    copies.push((at, (x + left.rem_euclid(side), y + top.rem_euclid(side))));
                    left = right;
                }
                top = bottom;
            }
        }
        libgfx::blit::blit_parts(fb, &tile.surface, &copies, scale);
    }

    /// Have a still texture ready on `part` of a canvas of that size.
    pub fn prepare_wall(&mut self, paint: Paint, part: Clip, size: (usize, usize)) -> Result<(), String> {
        let fits = |wall: &Wall| wall.paint == paint && (wall.surface.width(), wall.surface.height()) == size;
        let i = match self.walls.iter().position(fits) {
            Some(i) => i,
            None => {
                let surface = Surface::new(size.0, size.1, libgfx::surface::Format::BGRX).map_err(|e| format!("texture surface: {e}"))?;
                if self.walls.len() == 4 { self.walls.remove(0); }
                self.walls.push(Wall { paint, surface, done: Clip::new(part.x, part.y, 0, 0) });
                self.walls.len() - 1
            }
        };
        let Wall { surface, done, .. } = &mut self.walls[i];
        let all = if done.is_empty() { part } else { union(*done, part) };
        if all == *done { return Ok(()); }
        // The rows above and below what is done, and what is left of it and right of it.
        let new = [
            Clip::new(all.x, all.y, all.w, done.y - all.y), Clip::new(all.x, done.y + done.h, all.w, all.y + all.h - done.y - done.h),
            Clip::new(all.x, done.y, done.x - all.x, done.h), Clip::new(done.x + done.w, done.y, all.x + all.w - done.x - done.w, done.h),
        ];
        surface.batch(|fb| {
            let mut fills = Fills::default();
            for r in new.into_iter().filter(|r| !r.is_empty()) { pattern(fb, &mut fills, paint, r, (0, 0), 1); }
            fills.draw(fb);
        });
        *done = all;
        Ok(())
    }
    /// Draw a prepared still texture into `parts` of the canvas, as `draw` does.
    pub fn draw_wall(&self, fb: &mut Surface, paint: Paint, parts: &[Clip], origin: (i32, i32), scale: i32) {
        let Some(wall) = self.walls.iter().find(|wall| wall.paint == paint) else { return };
        let copies: Vec<_> = parts.iter().map(|p| (Clip::new(origin.0 + p.x * scale, origin.1 + p.y * scale, p.w * scale, p.h * scale), (p.x, p.y))).collect();
        libgfx::blit::blit_parts(fb, &wall.surface, &copies, scale);
    }
    pub fn drop_walls(&mut self) { self.walls.clear(); }
}

/// Fill `part` of a canvas, whose first pixel is at `origin`, with a still texture.
pub fn pattern(fb: &mut Surface, fills: &mut Fills, paint: Paint, part: Clip, origin: (i32, i32), scale: i32) {
    for y in part.y..part.y + part.h {
        let mut x = part.x;
        while x < part.x + part.w {
            let (start, color) = (x, paint.fill(x, y));
            x += 1;
            while x < part.x + part.w && paint.fill(x, y) == color { x += 1; }
            fills.add(fb, Clip::new(origin.0 + start * scale, origin.1 + y * scale, (x - start) * scale, scale), color);
        }
    }
}
/// The rows of a rectangle of that size with round corners, as parts of it.
pub fn rounded(w: i32, h: i32, radius: i32) -> Vec<Clip> {
    let radius = radius.min(w / 2).min(h / 2).max(0);
    let row = |y: i32| {
        // How far the row's middle lies above the middle of the corner's circle, in half pixels.
        let up = 2 * (radius - y) - 1;
        let half = super::canvas::textures::isqrt((4 * radius * radius - up * up).max(0));
        let inset = radius - (half + 1) / 2;
        Clip::new(inset, y, w - 2 * inset, 1)
    };
    let top: Vec<Clip> = (0..radius).map(row).collect();
    let foot = top.iter().map(|r| Clip::new(r.x, h - 1 - r.y, r.w, 1)).collect::<Vec<_>>();
    top.into_iter().chain([Clip::new(0, radius, w, h - 2 * radius)]).chain(foot).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shape's rows become few parts that cover just its pixels, and what covers those covers all.
    #[test]
    fn parts_hold_each_moving_pixel_once_and_a_rectangle_is_one() {
        let lava = Paint { texture: 9, color: [1, 2, 3] };
        let slime = |color| Paint { texture: 10, color };
        let mut canvas = Canvas::new(120, 90);
        canvas.textured(3, &[(4, 5), (60, 70)], 2, lava);
        canvas.textured(4, &[(80, 40), (110, 40)], 2, slime([9, 200, 9]));
        canvas.textured(1, &[(0, 80), (119, 60)], 5, slime([200, 9, 9]));
        canvas.erase(&[(30, 30)], super::super::canvas::Radius::Large);
        let mut living = Living::default();
        assert!(living.follow(&canvas) && !living.areas().is_empty() && living.areas().len() <= 3);
        let mut times = vec![0u8; 120 * 90];
        for (kind, parts) in &living.found.as_ref().unwrap().parts {
            for (x, y) in parts.iter().flat_map(|r| (r.y..r.y + r.h).flat_map(move |y| (r.x..r.x + r.w).map(move |x| (x, y)))) {
                let i = (y * 120 + x) as usize;
                assert_eq!((canvas.materials().unwrap()[i], &canvas.pixels()[i * 3..i * 3 + 3]), (kind.0, &kind.1[..]));
                assert!(living.areas().iter().any(|a| x >= a.x && y >= a.y && x < a.x + a.w && y < a.y + a.h));
                times[i] += 1;
            }
        }
        assert!(times.iter().zip(canvas.materials().unwrap()).all(|(&n, &m)| n == u8::from(m != 0)));
        let mut whole = Canvas::new(120, 90);
        whole.textured(3, &[(4, 5), (60, 70)], 2, lava);
        living.follow(&whole);
        assert_eq!(living.found.as_ref().unwrap().parts.iter().map(|(_, parts)| parts.len()).collect::<Vec<_>>(), [1]);
        whole.clear();
        assert!(!living.follow(&whole) && living.areas().is_empty());
    }
}
