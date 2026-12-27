//! What moves, on the screen: the materials' tiles as GPU pictures, and the parts of the drawing
//! that they fill (`super::screen`).
//!
//! A frame copies the tiles of its moment into the parts, on the GPU, and the bubbles over them. The CPU computes a
//! block of a tile only when a part first shows it, once in each picture, a few in each frame. While nothing moves
//! there is no tile, no part, and no time at which anything is due.
//!
//! From far off, where a tile shows as a few pixels and bubbles are too many to copy each, a frame draws every picture
//! of its moment once, bubbles and all, makes it as small as it shows, and lays that side by side (`Far`).
use super::{canvas::{materials::{self, Bubble, Material, BLOCK, BUBBLES, FRAMES, LARGEST, LAYERS, RATE, SHAPES}, shape::Row, textures::Paint, Point, Run}, cursors::overlap, libgfx, shapes, union, Clip, Color, Surface};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// A material, the color it was painted with, and where its pattern starts on the canvas.
pub type Kind = (u8, [u8; 3], Point);
/// The window knows the slime and the lava of a thing in which they flow by a pattern that starts so many of these farther
/// to the right (`Thing::named`), which is beyond every place that a drawing has. It looks as if it started where it does.
pub const NAMED: i32 = 1 << 27;
/// A kind as it looks, and the number that it is known by, 0 for none, in a view of that level.
pub fn unnamed((material, color, (x, y)): Kind, level: u8) -> (Kind, i32) {
    let by = NAMED >> level;
    let number = (x + by / 2).div_euclid(by);
    ((material, color, (x - number * by, y)), number)
}
/// What a tile is drawn for: the same, wherever the pattern starts.
type Dye = (u8, [u8; 3]);
fn dye((material, color, _): Kind) -> Dye { (material, materials::base(material, color)) }
/// The colors of materials that move at once; an area of one more keeps its plain color.
const DYES: usize = 24;
/// The pixels of tiles that keep a whole loop: 80 MiB of them, of which lava takes 64. A tile beyond that, or on a
/// machine with little memory left, moves in larger steps, for which there is a little more, `ROUGH`. One beyond that
/// too keeps what one moment shows. The window and the drawing need the other half of what the graphics card gives a program.
const KEPT: usize = 20 << 20;
const ROUGH: usize = 4 << 20;
/// The blocks that a frame draws for a tile. Until a whole loop is there, a part of the canvas can show the picture of
/// up to `LATE` moments ago, and the tile first gets the pictures of the larger steps, up to `AHEAD` moments early.
const EACH: u32 = 12;
const LATE: usize = 24;
const AHEAD: u32 = 24;
/// Whether so many pixels take at most half of the memory that the machine has left: what another program
/// or the desktop cannot get, it ends for.
fn affords(pixels: usize) -> bool {
    let left = std::fs::read_to_string("/proc/meminfo").ok().and_then(|text| {
        text.lines().find_map(|line| line.strip_prefix("MemAvailable:")?.trim().strip_suffix(" kB")?.parse::<usize>().ok())
    });
    left.is_none_or(|kib| pixels * 4 / 512 <= kib)
}
/// The side of the square that holds a bubble's shape.
const SHAPE: i32 = 2 * LARGEST + 1;

/// Put `runs` that lie on each other together: a filled rectangle is one part however high it is.
pub fn parts(runs: impl IntoIterator<Item = Run>) -> Vec<(Kind, Vec<Clip>)> {
    let mut all: Vec<(Kind, Vec<Clip>)> = Vec::new();
    // The parts that the row before ended with, and those of this one, by their place in `all`.
    let (mut above, mut here): (Vec<(usize, usize)>, Vec<(usize, usize)>) = Default::default();
    let (mut row, mut next) = (usize::MAX, 0);
    let mut places: BTreeMap<Kind, usize> = BTreeMap::new();
    for run in runs {
        if run.y != row {
            above = if row.wrapping_add(1) == run.y { std::mem::take(&mut here) } else { Vec::new() };
            here.clear();
            (row, next) = (run.y, 0);
        }
        let kind = (run.material, run.color, run.anchor);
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
        let k = *places.entry(kind).or_insert_with(|| { all.push((kind, Vec::new())); all.len() - 1 });
        all[k].1.push(Clip::new(x, y, w, 1));
        here.push((k, all[k].1.len() - 1));
    }
    all
}
/// Rows as rectangles, those with the same columns under each other as one.
pub fn stacked(rows: Vec<Row>) -> Vec<Clip> {
    let runs = rows.into_iter().map(|(y, x)| Run { x: x.start as usize, y: y as usize, width: x.len(), color: [0; 3], material: 0, anchor: (0, 0) });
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

/// Joins runs that come row by row from the left to the right, where one lies under another that is as wide and has the
/// same color.
#[derive(Default)]
pub struct Stack { above: Vec<(Clip, [u8; 3])>, row: Vec<(Clip, [u8; 3])>, at: usize }
impl Stack {
    /// One more run. `to` gets the rectangles to which nothing more comes.
    pub fn add(&mut self, run: Clip, color: [u8; 3], mut to: impl FnMut(Clip, [u8; 3])) {
        if self.row.last().is_some_and(|(last, _)| last.y + last.h != run.y + 1) { self.turn(&mut to); }
        while let Some((r, c)) = self.above.get(self.at).filter(|(r, _)| r.x < run.x) { to(*r, *c); self.at += 1; }
        let joined = self.above.get(self.at).filter(|(r, c)| (r.x, r.w, r.y + r.h, *c) == (run.x, run.w, run.y, color));
        let r = joined.map_or(run, |(r, _)| Clip::new(r.x, r.y, r.w, r.h + 1));
        self.at += usize::from(joined.is_some());
        self.row.push((r, color));
    }
    fn turn(&mut self, to: &mut impl FnMut(Clip, [u8; 3])) {
        for (r, c) in self.above.drain(..).skip(self.at) { to(r, c); }
        std::mem::swap(&mut self.above, &mut self.row);
        self.at = 0;
    }
    /// The picture ends.
    pub fn end(&mut self, mut to: impl FnMut(Clip, [u8; 3])) { self.turn(&mut to); self.turn(&mut to); }
}

/// Which of a material's pictures a tile keeps: all of them, those of larger steps, or what one moment shows, in
/// steps of the first or of the second size.
#[derive(Clone, Copy, PartialEq)]
enum Keeps { All, Rough, Few, FewRough }
impl Keeps {
    fn pictures(self, material: &Material) -> usize { match self { Self::All => material.pictures, Self::Rough => material.rough.0, _ => material.few.0 } }
    fn pixels(self, material: &Material) -> usize { self.pictures(material) * (material.side * material.side) as usize }
}
/// A tile's surface: a grid of the pictures it keeps.
struct Tile {
    surface: Surface,
    keeps: Keeps,
    side: i32,
    /// For each place in the grid the picture there, and which of its blocks are drawn, one bit each.
    holds: Vec<(usize, u64)>,
    /// What this moment shows: for each picture that it should the one that is there, and the blocks it needs.
    now: Vec<(usize, usize, u64)>,
    frame: u32,
    /// Whether it was made for a view from near.
    near: bool,
    /// When to look for more room, if the graphics card had none for what it should keep.
    again: Option<Instant>,
    /// The shapes of the bubbles, transparent round them, at each scale that shows any.
    sheets: Vec<(i32, Surface)>,
    far: Option<Far>,
}
/// The pictures of a tile that lie beside each other on its surface, of one with sides that long.
fn across(side: i32) -> usize { (4096 / side) as usize }
impl Tile {
    fn new(material: &Material, keeps: Keeps) -> Result<Self, String> {
        let (side, pictures) = (material.side as usize, keeps.pictures(material));
        let across = across(material.side);
        let surface = Surface::new(side * pictures.min(across), side * pictures.div_ceil(across), libgfx::surface::Format::BGRX).map_err(|e| format!("material surface: {e}"))?;
        Ok(Self { surface, keeps, side: material.side, holds: vec![(usize::MAX, 0); pictures], now: Vec::new(), frame: u32::MAX, near: true, again: None, sheets: Vec::new(), far: None })
    }
    /// Copy what another tile of the material has of the pictures that this one keeps.
    fn take_over(&mut self, old: Tile, material: &Material) {
        let (side, mut copies) = (self.side, Vec::new());
        for picture in 0..material.pictures {
            let ((to, kept), (from, there)) = (self.kept(material, picture), old.kept(material, picture));
            if (kept, there, old.holds[from].0) != (picture, picture, picture) { continue; }
            self.holds[to] = old.holds[from];
            let (x, y) = self.corner(to);
            copies.push((Clip::new(x, y, side, side), old.corner(from)));
        }
        libgfx::blit::blit_parts(&mut self.surface, &old.surface, &copies, 1);
        self.sheets = old.sheets;
    }
    /// The place in the grid that a picture has, and the picture that is kept for it.
    fn kept(&self, material: &Material, picture: usize) -> (usize, usize) {
        let rough = || (material.rough.1)(picture);
        match self.keeps { Keeps::All => (picture, picture), Keeps::Rough => rough(), Keeps::Few => ((material.few.1)(picture), picture), Keeps::FewRough => ((material.few.1)(picture), rough().1) }
    }
    /// Where a place in the grid lies on the surface.
    fn corner(&self, place: usize) -> (i32, i32) { let across = across(self.side); ((place % across) as i32 * self.side, (place / across) as i32 * self.side) }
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
    /// The blocks of each picture that `parts` of the pattern show at a moment.
    fn needs(&self, material: &Material, frame: u32, parts: &[Clip]) -> Vec<(usize, u64)> {
        let mut needs: Vec<(usize, u64)> = Vec::new();
        let shift = (material.shows)(frame, (0, 0)).1;
        for part in parts {
            on_tiles((material.side, material.side), material.slant, *part, shift, (BLOCK, BLOCK), |_, of, (u, v)| {
                let (picture, block) = ((material.shows)(frame, of).0, 1 << material.number((u / BLOCK, v / BLOCK)));
                match needs.iter_mut().find(|n| n.0 == picture) { Some(n) => n.1 |= block, None => needs.push((picture, block)) }
            });
        }
        needs
    }
    /// Which of those blocks of a picture are not there.
    fn missing(&self, material: &Material, (picture, blocks): (usize, u64)) -> u64 {
        let (place, picture) = self.kept(material, picture);
        let (held, done) = self.holds[place];
        if held == picture { blocks & !done } else { blocks }
    }
    /// Have the pictures ready that `parts` of the pattern show at a moment, or one from shortly before, and go on
    /// with those of the next moments. A frame draws up to `EACH` blocks, and more only for a part that has nothing
    /// to show.
    fn ready(&mut self, (material, color): (&Material, [u8; 3]), maker: &mut materials::Tile, frame: u32, parts: &[Clip]) {
        if self.frame != frame { (self.frame, self.now) = (frame, Vec::new()); }
        let (whole, all) = (matches!(self.keeps, Keeps::All | Keeps::Rough), material.pictures);
        let mut left = EACH;
        let mut now: Vec<(usize, u64, usize, u32)> = self.needs(material, frame, parts).into_iter().map(|(picture, mut blocks)| {
            let known = self.now.iter().find(|n| n.0 == picture);
            if let Some(known) = known { blocks |= known.2; }
            let lacks = |by: usize| (self.missing(material, ((picture + all - by) % all, blocks)).count_ones(), by);
            // How long ago the newest one was that is all there, or the one that lacks the least. What a part of the window
            // shows of this moment, the others show too.
            let (lacks, late) = match known {
                Some(known) => lacks((picture + all - known.1) % all),
                None => (0..if whole { all.min(LATE + 1) } else { 1 }).map(lacks).min().unwrap_or_default(),
            };
            (picture, blocks, late, lacks)
        }).collect();
        // Those that wait the longest come first.
        now.sort_by_key(|n| std::cmp::Reverse((n.3, n.2)));
        for (picture, blocks, late, lacks) in &mut now {
            let shows = (*picture + all - *late) % all;
            if *lacks > 0 {
                let missing = self.missing(material, (shows, *blocks));
                self.draw_blocks((material, color), maker, shows, missing);
                left = left.saturating_sub(*lacks);
            }
            self.now.retain(|n| n.0 != *picture);
            self.now.push((*picture, shows, *blocks));
        }
        if !whole { return; }
        // As many as there are left of those blocks of a picture.
        let mut some = |tile: &mut Self, picture: usize, blocks: u64| {
            let mut missing = tile.missing(material, (picture, blocks));
            while missing.count_ones() > left { missing &= missing - 1; }
            left -= missing.count_ones();
            tile.draw_blocks((material, color), maker, picture, missing);
            left > 0
        };
        // The larger steps first, and then each moment.
        for (picture, blocks, ..) in &now { if !some(self, (material.rough.1)(*picture).1, *blocks) { return; } }
        for (step, last) in [(4, AHEAD), (1, 8)] {
            for ahead in (0..=last).step_by(step) {
                for (picture, blocks) in self.needs(material, (frame + ahead) % FRAMES, parts) {
                    if !some(self, if step > 1 { (material.rough.1)(picture).1 } else { picture }, blocks) { return; }
                }
            }
        }
    }
    /// Draw blocks of a picture.
    fn draw_blocks(&mut self, (material, color): (&Material, [u8; 3]), maker: &mut materials::Tile, picture: usize, missing: u64) {
        if missing == 0 { return; }
        let (place, picture) = self.kept(material, picture);
        let (x, y) = self.corner(place);
        let (held, done) = &mut self.holds[place];
        if *held != picture { (*held, *done) = (picture, 0); }
        *done |= missing;
        let mut rects = vec![Vec::new(); material.levels()];
        for n in (0..material.blocks() as i32).filter(|n| missing >> n & 1 == 1) {
            let block = (n % (self.side / BLOCK), n / (self.side / BLOCK));
            for (row, levels) in maker(picture, block).chunks_exact(BLOCK as usize).enumerate() {
                layers(levels, |level, from, to| rects[usize::from(level)].push(Clip::new(x + block.0 * BLOCK + from, y + block.1 * BLOCK + row as i32, to - from, 1)));
            }
        }
        self.surface.batch(|fb| for (level, rects) in rects.iter().enumerate() {
            let c = material.shade(level as u8, color);
            shapes::fill_rects(fb, rects, Color::rgb(c[0], c[1], c[2]));
        });
    }
    fn pixels(&self) -> usize { self.surface.width() * self.surface.height() }
    /// Copy what it shows at a moment in parts of the pattern to places of a surface, `scale` pixels for each of theirs.
    fn draw_skin(&self, fb: &mut Surface, material: &Material, frame: u32, parts: impl Iterator<Item = (Clip, Point)>, scale: i32) {
        let shift = (material.shows)(frame, (0, 0)).1;
        let mut copies = Vec::with_capacity(parts.size_hint().0);
        for (part, to) in parts {
            let origin = (to.0 - part.x * scale, to.1 - part.y * scale);
            on_tiles((self.side, self.side), material.slant, part, shift, (self.side, self.side), |piece, of, (u, v)| {
                let (x, y) = self.shown(material, frame, of);
                copies.push((scaled(piece, origin, scale), (x + u, y + v)));
            });
        }
        libgfx::blit::blit_parts(fb, &self.surface, &copies, scale);
    }
    /// Where the picture lies that a tile of the pattern shows at a moment.
    fn shown(&self, material: &Material, frame: u32, of: Point) -> Point {
        let picture = (material.shows)(frame, of).0;
        let shows = self.now.iter().find(|n| n.0 == picture).map_or(picture, |n| n.1);
        self.corner(self.kept(material, shows).0)
    }
    /// Copy the bubbles over that.
    fn draw_bubbles(&self, fb: &mut Surface, frame: u32, parts: &[Clip], origin: Point, scale: i32) {
        let Some((_, sheet)) = self.sheets.iter().find(|(s, _)| *s == scale) else { return };
        let Some(near) = Near::of(parts) else { return };
        for layer in 0..LAYERS {
            let mut copies = Vec::new();
            for bubble in near.bubbles(layer).filter_map(|(i, j)| materials::bubble(i, j, frame)) {
                let reach = materials::radius(bubble.shape);
                for r in near.shared(Clip::new(bubble.x - reach, bubble.y - reach, 2 * reach + 1, 2 * reach + 1)) {
                    copies.push((scaled(r, origin, scale), ((bubble.shape as i32 * SHAPE + LARGEST + r.x - bubble.x) * scale, (LARGEST + r.y - bubble.y) * scale)));
                }
            }
            libgfx::blit::blit_over_parts(fb, sheet, &copies);
        }
    }
}
/// Where a part lies on a surface that has the first pixel of all at `origin`.
fn scaled(r: Clip, origin: Point, scale: i32) -> Clip { Clip::new(origin.0 + r.x * scale, origin.1 + r.y * scale, r.w * scale, r.h * scale) }

/// A material as it looks from far off: the pictures of a moment with their bubbles, if it has some, and from farther
/// those as small as they show, side by side as they lie on the drawing, as far as that repeats, `size` texels in all.
struct Far { level: u8, frame: u32, near: Option<Surface>, all: Option<Surface>, size: (i32, i32) }
impl Far {
    fn new(material: &Material, level: u8) -> Result<Self, String> {
        let surface = |w: i32, h: i32| Surface::new(w as usize, h as usize, libgfx::surface::Format::BGRX).map_err(|e| format!("far surface: {e}"));
        // Large enough that a view takes few copies of it.
        let long = |length: i32| { let length = length >> level; length * (256 / length).max(1) };
        let size = (long(material.period.0), long(material.period.1));
        let near = if material.bubbles { Some(surface(material.few.0 as i32 * material.side, material.side)?) } else { None };
        Ok(Self { level, frame: u32::MAX, near, all: if level > 0 { Some(surface(size.0, size.1)?) } else { None }, size })
    }
    /// Go on to a moment, for which the tile's pictures are ready.
    fn draw(&mut self, material: &Material, tile: &Tile, frame: u32) {
        if self.frame == frame { return; }
        self.frame = frame;
        let (few, side) = (material.few.0 as i32, material.side);
        if let Some(near) = &mut self.near { near.batch(|fb| {
            tile.draw_skin(fb, material, frame, [(Clip::new(0, 0, few * side, side), (0, 0))].into_iter(), 1);
            if let Some((_, sheet)) = tile.sheets.iter().find(|(scale, _)| *scale == 1) {
                // Those of a tile's cells, and again where the next tiles have them, which lie `slant` higher each.
                let last = side / BUBBLES - 1;
                for layer in 0..LAYERS {
                    let mut copies = Vec::new();
                    for bubble in materials::cells(layer, 0..=last, 0..=last).filter_map(|(i, j)| materials::bubble(i, j, frame)) {
                        let reach = materials::radius(bubble.shape);
                        for (i, j) in (-1..=1).flat_map(|i| (-1..=1).map(move |j| (i, j))) {
                            let (x, y) = (bubble.x + i * side, bubble.y - i * material.slant + j * side);
                            if x + reach < 0 || y + reach < 0 || x - reach >= side || y - reach >= side { continue; }
                            copies.push((Clip::new(x - reach, y - reach, 2 * reach + 1, 2 * reach + 1), (bubble.shape as i32 * SHAPE + LARGEST - reach, LARGEST - reach)));
                        }
                    }
                    libgfx::blit::blit_over_parts(fb, sheet, &copies);
                }
            }
        }); }
        let Some(all) = &mut self.all else { return };
        let (level, near) = (self.level, &self.near);
        all.batch(|fb| on_tiles((side >> level, side >> level), material.slant >> level, Clip::new(0, 0, self.size.0, self.size.1), (0, 0), (side >> level, side >> level), |piece, of, (u, v)| {
            let (on, (x, y)) = match near { Some(near) => (near, (near_x(material, frame, of), 0)), None => (&tile.surface, tile.shown(material, frame, of)) };
            libgfx::blit::blit_stretched(fb, on, piece, Clip::new(x + (u << level), y + (v << level), piece.w << level, piece.h << level));
        }));
    }
}
/// Where the picture that a tile shows lies among those of the moment, side by side.
fn near_x(material: &Material, frame: u32, of: Point) -> i32 {
    let picture = |of| (material.shows)(frame, of).0;
    (0..material.few.0 as i32).find(|i| picture((*i, 0)) == picture(of)).unwrap_or(0) * material.side
}

/// Split `part` of a pattern of tiles, each column of which lies `slant` lower than the one before it, where a piece of
/// that `size` of a tile ends. `to` gets each piece, its tile, and where on that it begins, which is `(right, down)`
/// farther than on the pattern.
fn on_tiles((wide, high): Point, slant: i32, part: Clip, (right, down): Point, size: Point, mut to: impl FnMut(Clip, Point, Point)) {
    let mut left = part.x;
    while left < part.x + part.w {
        let (i, u) = ((left + right).div_euclid(wide), (left + right).rem_euclid(wide));
        let w = (size.0 - u % size.0).min(part.x + part.w - left);
        let mut top = part.y;
        while top < part.y + part.h {
            let y = top + down + i * slant;
            let (j, v) = (y.div_euclid(high), y.rem_euclid(high));
            let h = (size.1 - v % size.1).min(part.y + part.h - top);
            to(Clip::new(left, top, w, h), (i, j), (u, v));
            top += h;
        }
        left += w;
    }
}
/// The same parts as the pattern that starts at `anchor` has them.
fn on_pattern(parts: &[Clip], anchor: Point) -> Vec<Clip> { parts.iter().map(|r| Clip::new(r.x - anchor.0, r.y - anchor.1, r.w, r.h)).collect() }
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

/// A still texture over a part of the drawing, for a shape that is being drawn with it: dragging the
/// shape larger computes only the pixels that it did not have yet. `far` as `pattern` takes it.
struct Wall { paint: Paint, far: u8, surface: Surface, area: Clip, done: Clip }
/// The still textures of the shapes in hand.
#[derive(Default)]
pub struct Walls(Vec<Wall>);
impl Walls {
    /// Have a still texture ready on a part of its pattern.
    fn ready(&mut self, (paint, far): (Paint, u8), part: Clip) -> Result<(), String> {
        /// A wall grows by so many pixels at a time.
        const BY: i32 = 256;
        let i = self.0.iter().position(|wall| (wall.paint, wall.far) == (paint, far));
        let covers = |a: Clip, b: Clip| union(a, b) == a;
        let i = match i {
            Some(i) if covers(self.0[i].area, part) => i,
            _ => {
                let old = i.map(|i| self.0.remove(i));
                let all = old.as_ref().map_or(part, |old| union(old.area, part));
                let (x, y) = (all.x.div_euclid(BY) * BY, all.y.div_euclid(BY) * BY);
                let up = |n: i32| (n + BY - 1).div_euclid(BY) * BY;
                let area = Clip::new(x, y, up(all.x + all.w) - x, up(all.y + all.h) - y);
                let mut surface = Surface::new(area.w as usize, area.h as usize, libgfx::surface::Format::BGRX).map_err(|e| format!("texture surface: {e}"))?;
                let done = old.map_or(Clip::new(part.x, part.y, 0, 0), |old| {
                    libgfx::blit::blit(&mut surface, &old.surface, old.area.x - x, old.area.y - y);
                    old.done
                });
                if self.0.len() == 4 { self.0.remove(0); }
                self.0.push(Wall { paint, far, surface, area, done });
                self.0.len() - 1
            }
        };
        let Wall { surface, done, area, .. } = &mut self.0[i];
        let all = if done.is_empty() { part } else { union(*done, part) };
        if all == *done { return Ok(()); }
        // The rows above and below what is done, and what is left of it and right of it.
        let new = [
            Clip::new(all.x, all.y, all.w, done.y - all.y), Clip::new(all.x, done.y + done.h, all.w, all.y + all.h - done.y - done.h),
            Clip::new(all.x, done.y, done.x - all.x, done.h), Clip::new(done.x + done.w, done.y, all.x + all.w - done.x - done.w, done.h),
        ];
        surface.batch(|fb| {
            let mut fills = Fills::default();
            for r in new.into_iter().filter(|r| !r.is_empty()) { pattern(fb, &mut fills, (paint, far), r, (-area.x, -area.y), 1); }
            fills.draw(fb);
        });
        *done = all;
        Ok(())
    }
    /// Have a sketch hold `rows` of a pattern in a still texture. It shows `part` of the pattern. `old` is the one from
    /// before, of which most can stay.
    pub fn sketch(&mut self, old: Option<Sketch>, paint: (Paint, u8), rows: Vec<Row>, part: Clip) -> Result<Sketch, String> {
        let rect = |(y, x): &Row| Clip::new(x.start, *y, x.end - x.start, 1);
        if let Some(all) = rows.iter().map(rect).reduce(union) { self.ready(paint, all)?; }
        let on = |r: Clip| Clip::new(r.x - part.x, r.y - part.y, r.w, r.h);
        let mut sketch = match old.filter(|old| (old.paint, old.part) == (paint, part)) {
            Some(old) => old,
            None => {
                let mut surface = Surface::new(part.w as usize, part.h as usize, libgfx::surface::Format::BGRA_PREMULTIPLIED).map_err(|e| format!("sketch surface: {e}"))?;
                shapes::clear_rects(&mut surface, &[Clip::new(0, 0, part.w, part.h)]);
                Sketch { paint, part, surface, rows: Vec::new() }
            }
        };
        let gone: Vec<Clip> = stacked(without(&sketch.rows, &rows)).into_iter().map(on).collect();
        let new = stacked(without(&rows, &sketch.rows));
        let wall = self.0.iter().find(|wall| (wall.paint, wall.far) == paint);
        sketch.surface.batch(|fb| {
            shapes::clear_rects(fb, &gone);
            if let Some(wall) = wall {
                let new: Vec<_> = new.into_iter().map(|r| (on(r), (r.x - wall.area.x, r.y - wall.area.y))).collect();
                libgfx::blit::blit_parts(fb, &wall.surface, &new, 1);
            }
        });
        sketch.rows = rows;
        Ok(sketch)
    }
    pub fn clear(&mut self) { self.0.clear(); }
}
/// A shape in progress in a still texture, as the window shows it and transparent round it. The specks
/// that a wide line of spray paint has are too many to draw all again for each move of the pointer, and
/// nearly all of them stay.
pub struct Sketch { paint: (Paint, u8), pub part: Clip, surface: Surface, rows: Vec<Row> }
impl Sketch {
    /// Draw what of it lies in a part of the drawing on a surface that has the drawing's first texel at `origin`.
    pub fn draw(&self, fb: &mut Surface, part: Clip, origin: Point) {
        libgfx::blit::blit_over_parts(fb, &self.surface, &[(Clip::new(origin.0 + part.x, origin.1 + part.y, part.w, part.h), (part.x - self.part.x, part.y - self.part.y))]);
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

#[derive(Default)]
pub struct Living {
    start: Option<Instant>,
    /// The moment the window shows.
    frame: u32,
    makers: BTreeMap<u8, materials::Tile>,
    tiles: BTreeMap<Dye, Tile>,
    /// From how far off the drawing shows (`Far`), if so.
    pub far: Option<u8>,
    /// The parts of the window that the next frame draws, if not only the app's damage.
    pub frames: Vec<Clip>,
    /// Whether the window was out of sight, and when that was read.
    away: Option<(Instant, bool)>,
    /// How often the graphics card had no room for a frame since something moves.
    refused: u8,
}
impl Living {
    fn moment(&self, now: Instant) -> u64 { self.start.map_or(0, |start| (now.duration_since(start).as_nanos() * u128::from(RATE) / 1_000_000_000) as u64) }
    /// Whether the window shows another moment than it is now.
    pub fn due(&self, now: Instant) -> bool { self.start.is_none() || self.moment(now) % u64::from(FRAMES) != u64::from(self.frame) }
    pub fn is_away(&self) -> bool { self.away.is_some_and(|(_, away)| away) }
    /// How long until the next moment.
    pub fn wake(&self, now: Instant) -> Duration {
        self.start.map_or(Duration::ZERO, |start| (start + Duration::from_nanos((self.moment(now) + 1) * 1_000_000_000 / u64::from(RATE) + 1)).saturating_duration_since(now))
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
    /// Drop the tiles of all but these kinds, unless the view passes by those that it had shown.
    pub fn keep(&mut self, kinds: &[Kind], passes: bool) {
        if !passes { self.tiles.retain(|of, _| kinds.iter().any(|kind| dye(*kind) == *of)); }
        if self.tiles.is_empty() { self.makers.clear(); }
        if kinds.is_empty() { self.refused = 0; }
    }
    /// Drop all the tiles after a frame that the graphics card refused, and have smaller ones from now on.
    pub fn yield_room(&mut self) {
        self.tiles.clear();
        self.refused = self.refused.saturating_add(1);
    }
    /// Have a tile for a kind, with room for its `whole` loop if that is worth it.
    fn hold(&mut self, kind: Kind, material: &Material, whole: bool) -> Result<(), String> {
        // From far off, where the sheet of the drawing is large, the larger steps are too small to see.
        let near = self.far.is_none();
        let now = Instant::now();
        if self.tiles.get(&dye(kind)).is_some_and(|tile| !whole || tile.keeps != Keeps::Few && tile.near == near && tile.again.is_none_or(|again| now < again)) { return Ok(()); }
        let kept: usize = self.tiles.iter().filter(|(of, tile)| **of != dye(kind) && matches!(tile.keeps, Keeps::All | Keeps::Rough)).map(|(_, tile)| tile.pixels()).sum();
        let fits = |keeps: Keeps, room: usize| { let pixels = keeps.pixels(material); kept + pixels <= room && affords(pixels) };
        let most = if !whole { Keeps::Few } else if near && self.refused == 0 && fits(Keeps::All, KEPT) { Keeps::All } else if self.refused < 2 && fits(Keeps::Rough, KEPT + ROUGH) { Keeps::Rough } else { Keeps::FewRough };
        // Where the graphics card has no more room, a smaller one does.
        let mut old = self.tiles.remove(&dye(kind));
        let mut made = Err(String::new());
        for keeps in [Keeps::All, Keeps::Rough, Keeps::FewRough, Keeps::Few].into_iter().skip_while(|keeps| *keeps != most) {
            // The card frees what the last zoom needed a little later, so there is more before long.
            let again = (keeps != most).then(|| now + Duration::from_secs(1));
            if let Some(tile) = old.take_if(|tile| tile.keeps == keeps) { self.tiles.insert(dye(kind), Tile { near, again, ..tile }); return Ok(()); }
            made = Tile::new(material, keeps).map(|tile| Tile { near, again, ..tile });
            if made.is_ok() { break; }
        }
        let mut tile = made?;
        if let Some(old) = old { tile.take_over(old, material); }
        self.tiles.insert(dye(kind), tile);
        Ok(())
    }
    /// Have this moment of a kind ready to draw in `parts`, `scale` pixels for each of theirs.
    pub fn prepare(&mut self, kind: Kind, parts: &[Clip], scale: i32, whole: bool) -> Result<(), String> {
        let kind = self.unnamed(kind);
        let Some(material) = materials::of(kind.0) else { return Ok(()) };
        // One more keeps its plain color.
        if self.tiles.len() >= DYES && !self.tiles.contains_key(&dye(kind)) { return Ok(()); }
        self.hold(kind, material, whole)?;
        let Some(tile) = self.tiles.get_mut(&dye(kind)) else { return Ok(()) };
        if material.bubbles && tile.sheets.iter().all(|(s, _)| *s != scale) { tile.draw_sheet(material, kind.1, scale)?; }
        let maker = self.makers.entry(kind.0).or_insert_with(|| material.tile());
        tile.ready((material, kind.1), maker, self.frame, &on_pattern(parts, kind.2));
        // What the graphics card refused is not on the tile.
        tile.surface.error().map_or(Ok(()), |e| Err(format!("material: {e}")))
    }
    fn unnamed(&self, kind: Kind) -> Kind { unnamed(kind, self.far.unwrap_or(0)).0 }
    /// The same for parts of the drawing, in texels.
    pub fn prepare_texels(&mut self, kind: Kind, parts: &[Clip]) -> Result<(), String> {
        let (Some(level), Some(material)) = (self.far, materials::of(kind.0)) else { return self.prepare(kind, parts, 1, true) };
        if level == 0 && !material.bubbles { return self.prepare(kind, parts, 1, true); }
        if self.tiles.get(&dye(kind)).and_then(|tile| tile.far.as_ref()).is_some_and(|far| (far.level, far.frame) == (level, self.frame)) { return Ok(()); }
        // All that a moment shows.
        self.prepare((kind.0, kind.1, (0, 0)), &[Clip::new(0, 0, material.few.0 as i32 * material.side, material.side)], 1, true)?;
        let Some(tile) = self.tiles.get_mut(&dye(kind)) else { return Ok(()) };
        let mut far = match tile.far.take().filter(|far| far.level == level) { Some(far) => far, None => Far::new(material, level)? };
        far.draw(material, tile, self.frame);
        tile.far = Some(far);
        Ok(())
    }
    /// Draw a kind into parts of the drawing, for which it is prepared, on a surface that has the drawing's first texel at
    /// `origin`.
    pub fn draw_texels(&self, fb: &mut Surface, kind: Kind, parts: &[Clip], origin: Point) {
        let kind = self.unnamed(kind);
        if self.look(kind).is_none() { return self.draw(fb, kind, parts, origin, 1); }
        self.draw_skin(fb, kind, parts.iter().map(|r| (*r, (r.x, r.y))), origin);
    }
    /// What shows a kind in texels where more than one of them can lie on a pixel of the window: it has its bubbles on it.
    fn look(&self, kind: Kind) -> Option<&Far> { self.tiles.get(&dye(kind))?.far.as_ref().filter(|far| self.far == Some(far.level)) }
    /// Draw a kind, but for bubbles that lie on it one by one (`draw_bubbles`), into parts of the drawing in texels, each of
    /// which shows what the kind has from the place beside it on.
    pub fn draw_skin(&self, fb: &mut Surface, kind: Kind, parts: impl Iterator<Item = (Clip, Point)>, origin: Point) {
        let kind = self.unnamed(kind);
        let Some(material) = materials::of(kind.0) else { return };
        let parts = parts.map(|(r, (x, y))| (Clip::new(x - kind.2.0, y - kind.2.1, r.w, r.h), (origin.0 + r.x, origin.1 + r.y)));
        let Some(far) = self.look(kind) else {
            match self.tiles.get(&dye(kind)) {
                Some(tile) => tile.draw_skin(fb, material, self.frame, parts, 1),
                None => { let [r, g, b] = dye(kind).1; shapes::fill_rects(fb, &parts.map(|(r, to)| Clip::new(to.0, to.1, r.w, r.h)).collect::<Vec<_>>(), Color::rgb(r, g, b)); }
            }
            return;
        };
        let mut copies = Vec::with_capacity(parts.size_hint().0);
        let place = |r: Clip, part: Clip, to: Point| Clip::new(to.0 + r.x - part.x, to.1 + r.y - part.y, r.w, r.h);
        let on = match (&far.all, &far.near) {
            (Some(all), _) => { for (part, to) in parts { on_tiles(far.size, 0, part, (0, 0), far.size, |r, _, on| copies.push((place(r, part, to), on))); } all }
            (None, Some(near)) => {
                let side = (material.side, material.side);
                for (part, to) in parts { on_tiles(side, material.slant, part, (0, 0), side, |r, of, (u, v)| copies.push((place(r, part, to), (near_x(material, self.frame, of) + u, v)))); }
                near
            }
            (None, None) => return,
        };
        libgfx::blit::blit_parts(fb, on, &copies, 1);
    }
    /// The bubbles that lie on a kind one by one, layer by layer, with their middles in a part of the drawing in texels, and
    /// how far each reaches.
    pub fn bubbles(&self, kind: Kind, part: Clip) -> [Vec<Bubble>; LAYERS as usize] {
        let kind = self.unnamed(kind);
        let shows = materials::of(kind.0).is_some_and(|material| material.bubbles) && self.look(kind).is_none() && !part.is_empty();
        let (x, y) = (part.x - kind.2.0, part.y - kind.2.1);
        let cell = |at: i32| at.div_euclid(BUBBLES);
        core::array::from_fn(|layer| if !shows { Vec::new() } else {
            materials::cells(layer as i32, cell(x)..=cell(x + part.w - 1), cell(y)..=cell(y + part.h - 1) + 1).filter_map(|(i, j)| materials::bubble(i, j, self.frame))
                .map(|bubble| Bubble { x: bubble.x + kind.2.0, y: bubble.y + kind.2.1, ..bubble }).collect()
        })
    }
    /// Draw bubbles of a kind of which no two meet, with their middles at places of the surface.
    pub fn draw_bubbles(&self, fb: &mut Surface, kind: Kind, bubbles: impl Iterator<Item = (usize, Point)>) {
        let Some((_, sheet)) = self.tiles.get(&dye(self.unnamed(kind))).and_then(|tile| tile.sheets.iter().find(|(scale, _)| *scale == 1)) else { return };
        let copies: Vec<_> = bubbles.map(|(shape, (x, y))| {
            let reach = materials::radius(shape);
            (Clip::new(x - reach, y - reach, 2 * reach + 1, 2 * reach + 1), (shape as i32 * SHAPE + LARGEST - reach, LARGEST - reach))
        }).collect();
        libgfx::blit::blit_over_parts(fb, sheet, &copies);
    }
    /// Draw a kind into `parts`, for which it is prepared, on a surface that has the first pixel of all at `origin`, and
    /// `scale` pixels for each.
    pub fn draw(&self, fb: &mut Surface, kind: Kind, parts: &[Clip], origin: Point, scale: i32) {
        let Some(material) = materials::of(kind.0) else { return };
        let Some(tile) = self.tiles.get(&dye(kind)) else {
            return shapes::fill_rects(fb, &parts.iter().map(|r| scaled(*r, origin, scale)).collect::<Vec<_>>(), { let [r, g, b] = dye(kind).1; Color::rgb(r, g, b) });
        };
        // All of it goes by the pattern's own places.
        let (parts, origin) = (&on_pattern(parts, kind.2)[..], (origin.0 + kind.2.0 * scale, origin.1 + kind.2.1 * scale));
        tile.draw_skin(fb, material, self.frame, parts.iter().map(|r| { let to = scaled(*r, origin, scale); (*r, (to.x, to.y)) }), scale);
        tile.draw_bubbles(fb, self.frame, parts, origin, scale);
    }
}

/// Fill `part` of a pattern, whose first pixel is at `origin`, with a still texture. From far off (`far`) each pixel is
/// the one of so many that is the first.
pub fn pattern(fb: &mut Surface, fills: &mut Fills, (paint, far): (Paint, u8), part: Clip, origin: Point, scale: i32) {
    for y in part.y..part.y + part.h {
        let mut x = part.x;
        while x < part.x + part.w {
            let (start, color) = (x, paint.fill(x << far, y << far));
            x += 1;
            while x < part.x + part.w && paint.fill(x << far, y << far) == color { x += 1; }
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
    use super::super::canvas::shape::Style;

    /// A shape's rows become few parts that cover just its pixels.
    #[test]
    fn parts_hold_each_moving_pixel_once_and_a_rectangle_is_one() {
        use super::super::canvas::{shape::Shape, Canvas};
        let lava = Paint { texture: 9, color: [1, 2, 3] };
        let slime = |color| Paint { texture: 10, color };
        let found = |canvas: &Canvas| { let mut runs = Vec::new(); canvas.living_runs(|run| runs.push(run)); parts(runs) };
        let mut canvas = Canvas::new(120, 90);
        canvas.shape(&Shape::new(3, Style::Filled, 1, &[(4, 5), (60, 70)]), lava);
        canvas.shape(&Shape::new(4, Style::Filled, 1, &[(80, 40), (110, 40)]), slime([9, 200, 9]));
        canvas.stroke(&[(0, 80), (119, 60)], 11, slime([200, 9, 9]));
        canvas.erase(&[(30, 30)], 21);
        let mut times = vec![0u8; 120 * 90];
        for (kind, parts) in found(&canvas) {
            for (x, y) in parts.iter().flat_map(|r| (r.y..r.y + r.h).flat_map(move |y| (r.x..r.x + r.w).map(move |x| (x, y)))) {
                let i = (y * 120 + x) as usize;
                assert_eq!((canvas.materials().unwrap()[i], &canvas.pixels()[i * 3..i * 3 + 3]), (kind.0, &kind.1[..]));
                times[i] += 1;
            }
        }
        assert!(times.iter().zip(canvas.materials().unwrap()).all(|(&n, &m)| n == u8::from(m != 0)));
        let mut whole = Canvas::new(120, 90);
        whole.shape(&Shape::new(3, Style::Filled, 1, &[(4, 5), (60, 70)]), lava);
        assert_eq!(found(&whole).iter().map(|(_, parts)| parts.len()).collect::<Vec<_>>(), [1]);
    }
    /// The pattern from far off repeats as often as it says, so that its copies meet without a seam.
    #[test]
    fn a_material_repeats_after_its_period() {
        for number in 1..=2 {
            let material = materials::of(number).unwrap();
            let (w, h) = material.period;
            let at = |x: i32, y: i32| {
                let mut found = None;
                on_tiles((material.side, material.side), material.slant, Clip::new(x, y, 1, 1), (0, 0), (material.side, material.side), |_, of, on| found = Some(((material.shows)(77, of).0, on)));
                found.unwrap()
            };
            for (x, y) in [(0, 0), (700, 13), (-5, 511), (4095, 300)] {
                assert_eq!(at(x, y), at(x + w, y));
                assert_eq!(at(x, y), at(x - 3 * w, y + 5 * h));
            }
        }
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
        use super::super::canvas::shape::Shape;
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
