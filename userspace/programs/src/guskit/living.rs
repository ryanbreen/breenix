//! What moves, on the screen: the materials' tiles as GPU pictures, and the parts of the window
//! that they fill.
//!
//! A frame copies the tile of its moment into the parts, on the GPU, and the bubbles over it. The
//! CPU computes a block of a tile only when a part first shows it, once in each picture, and finds the parts again only when the canvas changes. While
//! nothing moves there is no tile, no part, and no time at which anything is due.
use super::{canvas::{materials::{self, Material, BLOCK, BLOCKS, BUBBLES, FRAMES, FRAME_MS, LARGEST, LAYERS, SHAPES, SIDE}, shape::{Row, Style}, textures::Paint, Canvas, Point, Run}, libgfx, shapes, stroke::Stroke, union, Clip, Color, Surface};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// A material, and the color it was painted with.
pub type Kind = (u8, [u8; 3]);
/// The colors of materials that move at once; an area of one more keeps its plain color.
const KINDS: usize = 24;
/// The pixels of tiles that keep a whole loop: 96 MiB of them, of which lava takes 64. A tile beyond
/// that, or on a machine with little memory left, moves in larger steps, and so has fewer pictures.
const KEPT: usize = 24 << 20;
/// How many pictures such a step passes over.
const STEP: usize = 4;
/// Whether so many pixels take at most half of the memory that the machine has left: what another program
/// or the desktop cannot get, it ends for.
fn affords(pixels: usize) -> bool {
    let left = std::fs::read_to_string("/proc/meminfo").ok().and_then(|text| {
        text.lines().find_map(|line| line.strip_prefix("MemAvailable:")?.trim().strip_suffix(" kB")?.parse::<usize>().ok())
    });
    left.is_none_or(|kib| pixels * 4 / 512 <= kib)
}
/// The pieces of a material that a frame copies one by one. One in more of them, as under a scribble
/// of crayon, is copied whole, and then the still pixels on it through a veil.
const PIECES: usize = 256;
/// The materials that may have a veil, each a picture as large as the canvas.
const VEILS: usize = 4;
/// The pictures of a tile that lie beside each other on its surface.
const ACROSS: usize = 8;
/// The side of the square that holds a bubble's shape.
const SHAPE: i32 = 2 * LARGEST + 1;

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
/// Rows as rectangles, those with the same columns under each other as one.
pub fn stacked(rows: Vec<Row>) -> Vec<Clip> {
    let runs = rows.into_iter().map(|(y, x)| Run { x: x.start as usize, y: y as usize, width: x.len(), color: [0; 3], material: 0 });
    parts(runs).pop().map_or_else(Vec::new, |(_, parts)| parts)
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

/// A tile's surface: a grid of the pictures it keeps.
struct Tile {
    surface: Surface,
    /// Whether it was made for a whole loop, and which of its pictures it shows: each, or one in `STEP`.
    whole: bool,
    step: usize,
    /// For each place in the grid the picture there, and which of its blocks are drawn, one bit each.
    holds: Vec<(usize, u64)>,
    /// The shapes of the bubbles, transparent round them, at each scale that shows any.
    sheets: Vec<(i32, Surface)>,
}
const _: () = assert!(BLOCKS == u64::BITS as usize);
impl Tile {
    fn new(pictures: usize, whole: bool, step: usize) -> Result<Self, String> {
        let side = SIDE as usize;
        let surface = Surface::new(side * pictures.min(ACROSS), side * pictures.div_ceil(ACROSS), libgfx::surface::Format::BGRX).map_err(|e| format!("material surface: {e}"))?;
        Ok(Self { surface, whole, step, holds: vec![(usize::MAX, 0); pictures], sheets: Vec::new() })
    }
    /// The picture that a moment shows, and how far it is shifted.
    fn shows(&self, material: &Material, frame: u32) -> (usize, (i32, i32)) {
        let (picture, shift) = (material.shows)(frame);
        (picture - picture % self.step, shift)
    }
    /// Where a picture has its place in the grid.
    fn place(&self, picture: usize) -> (usize, i32, i32) {
        let i = picture / self.step % self.holds.len();
        (i, (i % ACROSS) as i32 * SIDE, (i / ACROSS) as i32 * SIDE)
    }
    /// The bubbles' shapes, beside each other, `scale` pixels for each of theirs.
    fn draw_sheet(&mut self, material: &Material, color: [u8; 3], scale: i32) -> Result<(), String> {
        let (w, h) = (SHAPE * scale * SHAPES as i32, SHAPE * scale);
        let mut sheet = Surface::new(w as usize, h as usize, libgfx::surface::Format::BGRA_PREMULTIPLIED).map_err(|e| format!("bubble surface: {e}"))?;
        sheet.batch(|fb| {
            shapes::clear_rects(fb, &[Clip::new(0, 0, w, h)]);
            let mut fills = Fills::default();
            for (shape, y, x) in (0..SHAPES).flat_map(|shape| (0..SHAPE * SHAPE).map(move |i| (shape, i / SHAPE, i % SHAPE))) {
                let Some(level) = materials::shape_at(shape, x - LARGEST, y - LARGEST) else { continue };
                fills.add(fb, Clip::new((shape as i32 * SHAPE + x) * scale, y * scale, scale, scale), material.shade(level, color));
            }
            fills.draw(fb);
        });
        self.sheets.push((scale, sheet));
        Ok(())
    }
    /// Draw the blocks of a picture that `parts` of the canvas show and that it does not have yet,
    /// at most so many.
    fn draw_blocks(&mut self, (material, color): (&Material, [u8; 3]), maker: &mut materials::Tile, frame: u32, parts: &[Clip], most: usize) {
        let (picture, shift) = self.shows(material, frame);
        let (place, x, y) = self.place(picture);
        let (held, done) = &mut self.holds[place];
        if *held != picture { (*held, *done) = (picture, 0); }
        let mut missing = 0u64;
        for part in parts { on_tiles(*part, shift, BLOCK, |_, (u, v)| missing |= 1 << materials::number((u / BLOCK, v / BLOCK))); }
        missing &= !*done;
        if missing == 0 { return; }
        let mut rects = vec![Vec::new(); material.levels()];
        for n in (0..BLOCKS as i32).filter(|n| missing >> n & 1 == 1).take(most) {
            *done |= 1 << n;
            let block = (n % (SIDE / BLOCK), n / (SIDE / BLOCK));
            for (row, levels) in maker(picture, block).chunks_exact(BLOCK as usize).enumerate() {
                layers(levels, |level, from, to| rects[usize::from(level)].push(Clip::new(x + block.0 * BLOCK + from, y + block.1 * BLOCK + row as i32, to - from, 1)));
            }
        }
        self.surface.batch(|fb| for (level, rects) in rects.iter().enumerate() {
            let c = material.shade(level as u8, color);
            shapes::fill_rects(fb, rects, Color::rgb(c[0], c[1], c[2]));
        });
    }
    fn pixels(&self) -> usize { self.holds.len() * (SIDE * SIDE) as usize }
}

/// Split `part` of the canvas where a tile, or with BLOCK for `size` a block of one, ends. `to` gets
/// each piece and where on the tile it begins, which is `(right, down)` farther than on the canvas.
fn on_tiles(part: Clip, (right, down): (i32, i32), size: i32, mut to: impl FnMut(Clip, (i32, i32))) {
    let mut left = part.x;
    while left < part.x + part.w {
        let u = (left + right).rem_euclid(SIDE);
        let w = (size - u % size).min(part.x + part.w - left);
        let mut top = part.y;
        while top < part.y + part.h {
            let (_, v) = materials::fold(left + right, top + down, 1);
            let h = (size - v % size).min(part.y + part.h - top);
            to(Clip::new(left, top, w, h), (u, v));
            top += h;
        }
        left += w;
    }
}
/// Give the stretches that show a row when each level is drawn over the lower ones: about half as
/// many as it has runs.
fn layers(levels: &[u8], mut to: impl FnMut(u8, i32, i32)) {
    let (mut open, mut x): (Vec<(u8, i32)>, i32) = Default::default();
    for run in levels.chunk_by(|a, b| a == b) {
        let mut from = x;
        while let Some((level, start)) = open.pop_if(|(level, _)| *level > run[0]) {
            to(level, start, x);
            from = start;
        }
        if open.last().is_none_or(|(level, _)| *level < run[0]) { open.push((run[0], from)); }
        x += run.len() as i32;
    }
    for (level, start) in open { to(level, start, x); }
}

/// A still texture over a part of the canvas, for a shape that is being drawn with it: dragging the
/// shape larger computes only the pixels that it did not have yet.
struct Wall { paint: Paint, surface: Surface, done: Clip }
/// A shape in progress in a still texture, as the window shows it and transparent round it. The specks
/// that a wide line of spray paint has are too many to draw all again for each move of the pointer, and
/// nearly all of them stay.
pub struct Sketch { paint: Paint, part: Clip, surface: Surface, rows: Vec<Row> }
impl Sketch {
    /// Draw what of it lies in `parts` of the canvas, as `Living::draw` does.
    pub fn draw(&self, fb: &mut Surface, parts: &[Clip], origin: (i32, i32), scale: i32) {
        let copies: Vec<_> = parts.iter().map(|p| (Clip::new(origin.0 + p.x * scale, origin.1 + p.y * scale, p.w * scale, p.h * scale), ((p.x - self.part.x) * scale, (p.y - self.part.y) * scale))).collect();
        libgfx::blit::blit_over_parts(fb, &self.surface, &copies);
    }
}
/// What of `rows` is not in `of`, both in their order.
fn without(rows: &[Row], of: &[Row]) -> Vec<Row> {
    let (mut left, mut first) = (Vec::new(), 0);
    for (y, x) in rows {
        while of.get(first).is_some_and(|(row, taken)| (*row, taken.end) <= (*y, x.start)) { first += 1; }
        let mut from = x.start;
        for (_, taken) in of[first..].iter().take_while(|(row, taken)| row == y && taken.start < x.end) {
            if taken.start > from { left.push((*y, from..taken.start)); }
            from = from.max(taken.end);
        }
        if from < x.end { left.push((*y, from..x.end)); }
    }
    left
}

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

/// Rectangles, by the cells of the canvas that each reaches into, so that a bubble meets only those
/// near it: a shape with long slanting sides has tens of thousands.
struct Near { first: (i32, i32), across: i32, down: i32, starts: Vec<usize>, parts: Vec<Clip> }
impl Near {
    fn of(parts: &[Clip]) -> Option<Self> {
        let all = parts.iter().copied().filter(|r| !r.is_empty()).reduce(union)?;
        let ((x0, y0), (x1, y1)) = Self::cells(all);
        let mut near = Self { first: (x0, y0), across: x1 - x0 + 1, down: y1 - y0 + 1, starts: Vec::new(), parts: Vec::new() };
        // How many each cell has, then where each cell's begin, and then the rectangles in their places.
        let mut next = vec![0; (near.across * near.down) as usize + 1];
        near.each(parts, |cell, _| next[cell + 1] += 1);
        for i in 1..next.len() { next[i] += next[i - 1]; }
        near.starts = next.clone();
        let mut sorted = vec![all; next[next.len() - 1]];
        near.each(parts, |cell, part| { sorted[next[cell]] = part; next[cell] += 1; });
        near.parts = sorted;
        Some(near)
    }
    /// The first and the last cell that a rectangle reaches into.
    fn cells(r: Clip) -> ((i32, i32), (i32, i32)) {
        let cell = |at: i32| at.div_euclid(BUBBLES);
        ((cell(r.x), cell(r.y)), (cell(r.x + r.w - 1), cell(r.y + r.h - 1)))
    }
    fn each(&self, parts: &[Clip], mut to: impl FnMut(usize, Clip)) {
        for part in parts.iter().filter(|r| !r.is_empty()) {
            let ((x0, y0), (x1, y1)) = Self::cells(*part);
            for (i, j) in (y0..=y1).flat_map(|j| (x0..=x1).map(move |i| (i, j))) { to(((j - self.first.1) * self.across + i - self.first.0) as usize, *part); }
        }
    }
    fn cell(&self, (i, j): (i32, i32)) -> &[Clip] {
        let (i, j) = (i - self.first.0, j - self.first.1);
        if !(0..self.across).contains(&i) || !(0..self.down).contains(&j) { return &[]; }
        let at = (j * self.across + i) as usize;
        &self.parts[self.starts[at]..self.starts[at + 1]]
    }
    /// The cells whose bubbles can reach the rectangles.
    fn bubbles(&self, layer: i32) -> impl Iterator<Item = (i32, i32)> {
        const _: () = assert!(LARGEST < BUBBLES);
        materials::cells(layer, self.first.0 - 1..=self.first.0 + self.across, self.first.1 - 1..=self.first.1 + self.down)
    }
    /// What `part` shares with each of the rectangles.
    fn shared(&self, part: Clip) -> impl Iterator<Item = Clip> + '_ {
        let ((x0, y0), (x1, y1)) = Self::cells(part);
        (y0..=y1).flat_map(move |j| (x0..=x1).map(move |i| (i, j))).flat_map(move |cell| {
            // One that lies in several of the cells counts in the first that the two share.
            self.cell(cell).iter().map(move |r| overlap(*r, part)).filter(move |r| !r.is_empty() && Self::cells(*r).0 == cell)
        })
    }
}

/// The shapes in progress, each with its corners, the part of the canvas that the window shows, the
/// canvas's size, and the scale: all that their pixels depend on.
#[derive(PartialEq)]
struct Made { shapes: Vec<(usize, i32, Style, Paint, Vec<Point>)>, part: Clip, size: (usize, usize), scale: i32 }

#[derive(Default)]
pub struct Living {
    start: Option<Instant>,
    /// The moment the window shows.
    frame: u32,
    makers: BTreeMap<u8, materials::Tile>,
    tiles: BTreeMap<Kind, Tile>,
    walls: Vec<Wall>,
    sketches: Vec<Sketch>,
    /// The lines and the shapes in progress: each paint and the parts of the canvas that it fills, or
    /// for a still texture the part where its sketch is, in the order of the sketches.
    pub shapes: Vec<(Paint, Vec<Clip>)>,
    /// What `shapes` was made from.
    made: Option<Made>,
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
        let ready = found.parts.iter().enumerate().try_for_each(|(i, (kind, parts))| self.prepare(*kind, found.veiled.get(i).map_or(parts, |veiled| &veiled.areas), 1, true));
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
    /// Have this moment of a kind ready to draw in `parts` of the canvas, `scale` pixels for each of
    /// theirs, with room for its `whole` loop if that is worth it.
    pub fn prepare(&mut self, kind: Kind, parts: &[Clip], scale: i32, whole: bool) -> Result<(), String> {
        let Some(material) = materials::of(kind.0) else { return Ok(()) };
        if self.tiles.get(&kind).is_none_or(|tile| whole && !tile.whole) {
            let kept: usize = self.tiles.values().filter(|tile| tile.holds.len() > 1).map(Tile::pixels).sum();
            let fits = |pictures: usize| { let pixels = pictures * (SIDE * SIDE) as usize; kept + pixels <= KEPT && affords(pixels) };
            let (pictures, step) = match material.pictures {
                _ if !whole => (1, 1),
                all if fits(all) => (all, 1),
                all if all >= STEP && fits(all / STEP) => (all / STEP, STEP),
                all => (1, all.min(STEP)),
            };
            self.tiles.insert(kind, Tile::new(pictures, whole, step)?);
        }
        let Some(tile) = self.tiles.get_mut(&kind) else { return Ok(()) };
        if material.bubbles && tile.sheets.iter().all(|(s, _)| *s != scale) { tile.draw_sheet(material, kind.1, scale)?; }
        let maker = self.makers.entry(kind.0).or_insert_with(|| material.tile());
        tile.draw_blocks((material, kind.1), maker, self.frame, parts, BLOCKS);
        // Half of the next picture, so that no frame has a whole one to draw.
        if whole && tile.holds.len() > 1 {
            let now = tile.shows(material, self.frame).0;
            if let Some(next) = (1..FRAMES).map(|i| (self.frame + i) % FRAMES).find(|&f| tile.shows(material, f).0 != now) {
                tile.draw_blocks((material, kind.1), maker, next, parts, BLOCKS / 2);
            }
        }
        Ok(())
    }
    /// Draw a kind into `parts` of the canvas, for which it is prepared. The canvas's first pixel is
    /// at `origin`, `scale` pixels for each.
    pub fn draw(&self, fb: &mut Surface, kind: Kind, parts: &[Clip], origin: (i32, i32), scale: i32) {
        let (Some(material), Some(tile)) = (materials::of(kind.0), self.tiles.get(&kind)) else { return };
        let (picture, shift) = tile.shows(material, self.frame);
        let (_, x, y) = tile.place(picture);
        let on = |r: Clip| Clip::new(origin.0 + r.x * scale, origin.1 + r.y * scale, r.w * scale, r.h * scale);
        let mut copies = Vec::with_capacity(parts.len());
        for part in parts { on_tiles(*part, shift, SIDE, |piece, (u, v)| copies.push((on(piece), (x + u, y + v)))); }
        libgfx::blit::blit_parts(fb, &tile.surface, &copies, scale);
        let Some((_, sheet)) = tile.sheets.iter().find(|(s, _)| *s == scale) else { return };
        let Some(near) = Near::of(parts) else { return };
        for layer in 0..LAYERS {
            copies.clear();
            for bubble in near.bubbles(layer).filter_map(|(i, j)| materials::bubble(i, j, self.frame)) {
                let reach = materials::radius(bubble.shape);
                for r in near.shared(Clip::new(bubble.x - reach, bubble.y - reach, 2 * reach + 1, 2 * reach + 1)) {
                    copies.push((on(r), ((bubble.shape as i32 * SHAPE + LARGEST + r.x - bubble.x) * scale, (LARGEST + r.y - bubble.y) * scale)));
                }
            }
            libgfx::blit::blit_over_parts(fb, sheet, &copies);
        }
    }

    /// Have the shapes in progress ready, as `shapes`, where the window shows `part` of a canvas of that
    /// size. While something only moves in them, they stay as they were.
    pub fn prepare_shapes<'a>(&mut self, strokes: impl Iterator<Item = Stroke<'a>>, part: Clip, size: (usize, usize), scale: i32) -> Result<(), String> {
        let shapes = strokes.map(|s| (s.tool, s.width, s.style, s.paint, s.points.to_vec())).collect();
        let made = Made { shapes, part, size, scale };
        if self.made.as_ref() == Some(&made) { return Ok(()); }
        self.made = None;
        self.shapes.clear();
        let within = (part.x..part.x + part.w, part.y..part.y + part.h);
        let mut sketched = 0;
        for (tool, width, style, paint, points) in &made.shapes {
            for (paint, rows) in (Stroke { tool: *tool, width: *width, style: *style, paint: *paint, points }).layers(&within) {
                let mut parts = stacked(rows.clone());
                if !paint.is_plain() && paint.material() == 0 {
                    let Some(all) = parts.into_iter().reduce(union) else { continue };
                    self.prepare_wall(paint, all, size)?;
                    self.sketch(sketched, paint, rows, part, scale)?;
                    sketched += 1;
                    parts = vec![all];
                }
                self.shapes.push((paint, parts));
            }
        }
        self.keep_sketches(sketched);
        self.made = Some(made);
        Ok(())
    }
    /// Have a still texture ready on `part` of a canvas of that size.
    fn prepare_wall(&mut self, paint: Paint, part: Clip, size: (usize, usize)) -> Result<(), String> {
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
    /// Have a sketch hold `rows` of the canvas in a still texture whose wall is prepared there. The window
    /// shows `part` of the canvas, `scale` pixels for each of its.
    fn sketch(&mut self, i: usize, paint: Paint, rows: Vec<Row>, part: Clip, scale: i32) -> Result<(), String> {
        let Some(wall) = self.walls.iter().find(|wall| wall.paint == paint) else { return Ok(()) };
        let on = |r: Clip| Clip::new((r.x - part.x) * scale, (r.y - part.y) * scale, r.w * scale, r.h * scale);
        let (w, h) = (part.w * scale, part.h * scale);
        if self.sketches.get(i).is_none_or(|old| (old.paint, old.part) != (paint, part) || old.surface.width() != w as usize) {
            self.sketches.truncate(i);
            let mut surface = Surface::new(w as usize, h as usize, libgfx::surface::Format::BGRA_PREMULTIPLIED).map_err(|e| format!("sketch surface: {e}"))?;
            shapes::clear_rects(&mut surface, &[Clip::new(0, 0, w, h)]);
            self.sketches.push(Sketch { paint, part, surface, rows: Vec::new() });
        }
        let old = &mut self.sketches[i];
        let gone: Vec<Clip> = stacked(without(&old.rows, &rows)).into_iter().map(on).collect();
        let new: Vec<_> = stacked(without(&rows, &old.rows)).into_iter().map(|r| (on(r), (r.x, r.y))).collect();
        old.surface.batch(|fb| {
            shapes::clear_rects(fb, &gone);
            libgfx::blit::blit_parts(fb, &wall.surface, &new, scale);
        });
        old.rows = rows;
        Ok(())
    }
    pub fn sketches(&self) -> std::slice::Iter<'_, Sketch> { self.sketches.iter() }
    /// Drop all sketches but the first so many, and with the last one the walls.
    fn keep_sketches(&mut self, many: usize) {
        self.sketches.truncate(many);
        if many == 0 { self.walls.clear(); }
    }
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
        canvas.shape(&super::super::canvas::shape::Shape::new(3, super::super::canvas::shape::Style::Filled, 1, &[(4, 5), (60, 70)]), lava);
        canvas.shape(&super::super::canvas::shape::Shape::new(4, super::super::canvas::shape::Style::Filled, 1, &[(80, 40), (110, 40)]), slime([9, 200, 9]));
        canvas.stroke(&[(0, 80), (119, 60)], 11, slime([200, 9, 9]));
        canvas.erase(&[(30, 30)], 21);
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
        whole.shape(&super::super::canvas::shape::Shape::new(3, super::super::canvas::shape::Style::Filled, 1, &[(4, 5), (60, 70)]), lava);
        living.follow(&whole);
        assert_eq!(living.found.as_ref().unwrap().parts.iter().map(|(_, parts)| parts.len()).collect::<Vec<_>>(), [1]);
        whole.clear();
        assert!(!living.follow(&whole) && living.areas().is_empty());
    }
    /// A bubble finds what it lies on among the pieces of a large zigzag as if it looked at each of them,
    /// and looks at few.
    #[test]
    fn a_bubble_meets_only_the_pieces_near_it() {
        let corners: Vec<Point> = (0..200).map(|i| if i % 2 == 0 { (10 + i * 6, 5) } else { (710 + i * 6, 705) }).collect();
        let whole = (0..2048, 0..1536);
        let zigzag = |corners| stacked(super::super::canvas::shape::Shape::new(9, Style::Outline, 5, corners).layers(Paint { texture: 10, color: [1; 3] }, &whole).remove(0).1);
        let key = |r: &Clip| (r.y, r.x, r.w, r.h);
        for (parts, most) in [(zigzag(&corners[..]), 40), (zigzag(&corners[..9]), 40), (vec![Clip::new(-40, 3, 900, 700), Clip::new(860, 3, 1, 40)], 1000)] {
            let near = Near::of(&parts).unwrap();
            let mut looks = 0;
            for bubble in (0..LAYERS).flat_map(|layer| near.bubbles(layer)).filter_map(|(i, j)| materials::bubble(i, j, 3)) {
                let round = Clip::new(bubble.x - LARGEST, bubble.y - LARGEST, SHAPE, SHAPE);
                let ((x0, y0), (x1, y1)) = Near::cells(round);
                looks += (y0..=y1).flat_map(|j| (x0..=x1).map(move |i| (i, j))).map(|cell| near.cell(cell).len()).sum::<usize>();
                // One in some is held against the plain search, which is what takes so long.
                if parts.len() > 4000 && bubble.x % 16 != 0 { continue; }
                let mut found: Vec<_> = near.shared(round).collect();
                let mut all: Vec<_> = parts.iter().map(|part| overlap(*part, round)).filter(|r| !r.is_empty()).collect();
                found.sort_by_key(key);
                all.sort_by_key(key);
                assert_eq!(found, all);
            }
            assert!(looks <= parts.len() * most, "{looks} looks at {} pieces", parts.len());
        }
        assert!(zigzag(&corners[..]).len() > 50_000);
        assert!(Near::of(&[]).is_none() && Near::of(&[Clip::new(3, 3, 0, 5)]).is_none());
    }
    /// What a sketch takes away and adds makes the rows before into the rows after.
    #[test]
    fn a_sketch_changes_by_just_the_pixels_that_differ() {
        use super::super::canvas::shape::{Shape, Style};
        let set = |rows: &[Row]| rows.iter().flat_map(|(y, x)| x.clone().map(move |x| (*y, x))).collect::<std::collections::BTreeSet<_>>();
        for texture in [1, 3, 4] {
            let rows = |x| Shape::new(3, Style::Outline, 12, &[(20, 20), (x, 60)]).layers(Paint { texture, color: [1, 2, 3] }, &(0..120, 0..90)).remove(0).1;
            let (a, b) = (rows(70), rows(76));
            for (a, b) in [(&a, &b), (&b, &a), (&a, &Vec::new()), (&Vec::new(), &a)] {
                let left = without(a, b);
                assert!(set(&left) == &set(a) - &set(b) && left.iter().map(|(_, x)| x.len()).sum::<usize>() == set(&left).len());
            }
            assert!(set(&without(&b, &a)).len() * 3 < set(&b).len());
        }
    }
}
