//! What moves on the canvas. The canvas holds a material's number for each of its pixels and the
//! color it was painted with; how the pixel looks is a function of its place, of that color, and of
//! the time, computed for the screen and never kept.
//!
//! A material is one entry in `MATERIALS` and a function that draws a square tile as a level for
//! each pixel, one block at a time, in the few pictures that the `FRAMES` moments of a loop show.
//! The tile repeats over the canvas without a seam, and the loop over time, and the material's `ramp` gives a level its
//! color. What an eye would find again in the next tile, bubbles, lies on top, each where the
//! canvas's own place says. A material knows nothing of the shape it fills.
use super::{alloc::{boxed::Box, vec::Vec}, textures::{hash, noise_on}, Color};
use core::ops::RangeInclusive;

pub const LAVA: u8 = 1;
pub const SLIME: u8 = 2;
/// The materials, by number less one: 0 on the canvas is a pixel that stays as it is.
pub const MATERIALS: [Material; 2] = [
    Material { color: Some([232, 84, 20]), pictures: 64, tile: lava, shows: |frame| ((frame / 2) as usize, (0, 0)), bubbles: false, ramp: &LAVA_RAMP },
    Material { color: None, pictures: 4, tile: slime, shows: slime_sways, bubbles: true, ramp: &SLIME_RAMP },
];
/// The moments of a loop, and how long each shows.
pub const FRAMES: u32 = 128;
pub const FRAME_MS: u64 = 33;
/// The side of a tile, in pixels.
pub const SIDE: i32 = 512;
/// How much lower each column of tiles lies than the one to its left, so that no row of the canvas
/// meets the same part of the tile twice.
const SLANT: i32 = 192;
/// The side of a block, the part of a tile that is drawn at once: 64 of them make a tile.
pub const BLOCK: i32 = 64;

pub struct Material {
    /// Its color whatever the color chosen, for one that has its own.
    color: Option<Color>,
    /// How many pictures of its tile there are.
    pub pictures: usize,
    /// Makes what draws them.
    tile: fn() -> Tile,
    /// The picture that a moment shows, and how far to the right of a place and below it on that
    /// picture the pixel lies that the place shows.
    pub shows: fn(u32) -> (usize, (i32, i32)),
    /// Whether bubbles rise in it.
    pub bubbles: bool,
    /// Each level's strength of 256 of the base color, and what is added to it.
    ramp: &'static [(u16, Color)],
}
/// The levels of a picture's block, row by row. It keeps what is the same in each picture.
pub type Tile = Box<dyn FnMut(usize, (i32, i32)) -> Vec<u8>>;
impl Material {
    pub fn levels(&self) -> usize { self.ramp.len() }
    pub fn tile(&self) -> Tile { (self.tile)() }
    /// The level of each place of the canvas at a moment.
    pub fn moment(&self, frame: u32) -> impl FnMut(i32, i32) -> u8 {
        let (picture, (right, down)) = (self.shows)(frame);
        let (mut tile, bubbles) = (self.tile(), self.bubbles);
        let mut blocks = [const { None }; BLOCKS];
        move |x, y| {
            let bubble = || {
                let (i, j) = (x.div_euclid(BUBBLES), y.div_euclid(BUBBLES));
                (0..LAYERS).rev().flat_map(|layer| cells(layer, i - 1..=i + 1, j - 1..=j + 1)).find_map(|(i, j)| {
                    let bubble = bubble(i, j, frame)?;
                    shape_at(bubble.shape, x - bubble.x, y - bubble.y)
                })
            };
            bubbles.then(bubble).flatten().unwrap_or_else(|| {
                let (x, y) = fold(x + right, y + down, 1);
                let block = (x / BLOCK, y / BLOCK);
                blocks[number(block)].get_or_insert_with(|| tile(picture, block))[(y % BLOCK * BLOCK + x % BLOCK) as usize]
            })
        }
    }
    /// A level's color over `base`.
    pub fn shade(&self, level: u8, base: Color) -> Color {
        let (strength, light) = self.ramp[usize::from(level)];
        core::array::from_fn(|i| {
            let v = i32::from(base[i]) * i32::from(strength) / 256;
            (v + (255 - v) * i32::from(light[i]) / 255) as u8
        })
    }
}
/// The material with that number, unless it is 0 or unknown.
pub fn of(number: u8) -> Option<&'static Material> { MATERIALS.get(usize::from(number).checked_sub(1)?) }
/// The color the canvas holds under material `number` painted with `color`.
pub fn base(number: u8, color: Color) -> Color { of(number).and_then(|m| m.color).unwrap_or(color) }

/// A quarter of a sine wave, by 64ths of the whole circle, of 256.
const SINE: [i32; 17] = [0, 25, 50, 74, 98, 121, 142, 162, 181, 198, 213, 226, 237, 245, 251, 255, 256];
/// The sine of `turn` 256ths of a circle, of 256.
fn sin(turn: i32) -> i32 {
    let t = turn.rem_euclid(256);
    let (quarter, part) = (t / 64, t % 64);
    let at = if quarter % 2 == 0 { part } else { 64 - part };
    let v = SINE[(at / 4) as usize] + (SINE[(at / 4 + 1).min(16) as usize] - SINE[(at / 4) as usize]) * (at % 4) / 4;
    if quarter < 2 { v } else { -v }
}

/// How many blocks a tile has, and the number of one of them.
pub const BLOCKS: usize = ((SIDE / BLOCK) * (SIDE / BLOCK)) as usize;
pub fn number((i, j): (i32, i32)) -> usize { (j * (SIDE / BLOCK) + i) as usize }
/// Each place of a block, row by row.
fn places((i, j): (i32, i32)) -> impl Iterator<Item = (i32, i32)> { (j * BLOCK..(j + 1) * BLOCK).flat_map(move |y| (i * BLOCK..(i + 1) * BLOCK).map(move |x| (x, y))) }
/// Where on the tile the cell `(i, j)` of the canvas lies, of cells `size` pixels wide.
pub fn fold(i: i32, j: i32, size: i32) -> (i32, i32) {
    let n = SIDE / size;
    (i.rem_euclid(n), (j + i.div_euclid(n) * (SLANT / size)).rem_euclid(n))
}
/// Noise on the tile, with bumps of `size` pixels, at a place in `parts` of a pixel.
fn noise(x: i32, y: i32, size: i32, parts: i32, seed: u32) -> i32 { noise_on(x, y, (size * parts, size * parts), seed, |i, j| fold(i, j, size)) }
/// A moment as 256ths of the loop.
fn turn(frame: u32) -> i32 { (frame % FRAMES * 256 / FRAMES) as i32 }

/// Dark crust in plates that drift, and between them cracks that glow, brighter and dimmer.
fn lava() -> Tile {
    const PLATE: i32 = 32;
    /// The plates that reach into a block, on each side of it and across.
    const BEYOND: i32 = 2;
    const ACROSS: i32 = BLOCK / PLATE + 2 * BEYOND;
    /// A place, in eighths of a pixel, moved a little so that the cracks wander; the heat that comes
    /// by there, and how rough the crust is.
    struct Spot { x: i32, y: i32, heat: i32, rough: i32 }
    let spot = |(x, y): (i32, i32)| {
        let warp = |seed: u32| (noise(x, y, 16, 1, seed) - 128) / 16 + (noise(x, y, 8, 1, seed + 1) - 128) / 32;
        let rough = noise(x, y, 4, 1, 83) + (hash(x / 2, y / 2, 89) & 63) as i32;
        Spot { x: (x + warp(67)) * 8, y: (y + warp(71)) * 8, heat: noise(x, y, 32, 1, 79), rough: rough / 40 }
    };
    let mut spots: [Option<Vec<Spot>>; BLOCKS] = [const { None }; BLOCKS];
    Box::new(move |picture, block| {
        let turn = turn(picture as u32 * 2);
        // The plates' middles; each goes round its own small circle.
        let (i, j) = (block.0 * BLOCK / PLATE - BEYOND, block.1 * BLOCK / PLATE - BEYOND);
        let plates: Vec<(i32, i32, i32)> = (j..j + ACROSS).flat_map(|j| (i..i + ACROSS).map(move |i| (i, j))).map(|(i, j)| {
            let (u, v) = fold(i, j, PLATE);
            let h = hash(u, v, 73) as i32;
            let phase = (h >> 10 & 255) + if h >> 18 & 1 == 0 { turn } else { -turn };
            (i * PLATE * 8 + 48 + (h & 31) * 5 + sin(phase + 64) * 34 / 256, j * PLATE * 8 + 48 + (h >> 5 & 31) * 5 + sin(phase) * 34 / 256, h >> 19 & 7)
        }).collect();
        let (crust, top) = (LAVA_CRUST as i32, LAVA_RAMP.len() as i32 - 1);
        spots[number(block)].get_or_insert_with(|| places(block).map(spot).collect()).iter().map(|spot| {
            let (cx, cy) = (spot.x.div_euclid(PLATE * 8) - i, spot.y.div_euclid(PLATE * 8) - j);
            // The two nearest plates: the crack is where they are equally far.
            let (mut first, mut second, mut plate) = (i32::MAX, i32::MAX, 0);
            for row in cy - 1..=cy + 1 {
                let from = (row * ACROSS + cx - 1) as usize;
                for &(mx, my, kind) in &plates[from..from + 3] {
                    let d = (spot.x - mx) * (spot.x - mx) + (spot.y - my) * (spot.y - my);
                    if d < first { (second, first, plate) = (first, d, kind); } else if d < second { second = d; }
                }
            }
            let edge = (second as f32).sqrt() as i32 - (first as f32).sqrt() as i32;
            // A wave of heat that rolls along the cracks widens them as it passes.
            let glow = 46 + (sin(turn + spot.heat * 2) + 256) * 34 / 512;
            // Each plate has its own shade.
            if edge < glow { (crust + (glow - edge) * (top - crust) / glow) as u8 } else { ((plate + spot.rough) / 2).min(crust - 1) as u8 }
        }).collect()
    })
}
/// The levels of `LAVA_RAMP` that are crust.
const LAVA_CRUST: usize = 7;
const LAVA_RAMP: [(u16, Color); 24] = [
    (0, [30, 12, 12]), (0, [36, 14, 13]), (0, [43, 17, 14]), (0, [51, 20, 16]), (0, [59, 23, 17]), (0, [68, 27, 19]), (0, [78, 31, 21]),
    (0, [98, 22, 12]), (0, [124, 26, 10]), (0, [152, 32, 8]), (0, [178, 40, 6]), (0, [200, 50, 5]), (0, [218, 64, 5]), (0, [232, 80, 6]),
    (0, [242, 98, 8]), (0, [249, 116, 10]), (0, [253, 134, 14]), (0, [255, 152, 20]), (0, [255, 170, 30]), (0, [255, 188, 44]),
    (0, [255, 205, 64]), (0, [255, 221, 92]), (0, [255, 236, 130]), (0, [255, 247, 176]),
];

/// A glossy skin that heaves slowly: swells lit from the upper left, with a gloss where one faces
/// the light. It sways as a whole, by half pixels: its pictures are the skin half a pixel to the
/// right, below, and both.
fn slime() -> Tile {
    /// Where the light comes from, in pixels to the left and above.
    const LIT: i32 = 4;
    const WIDE: i32 = BLOCK + LIT;
    Box::new(|picture, (i, j)| {
        let (right, down) = (picture as i32 % 2, picture as i32 / 2);
        // How high the skin is at each place of the block, and of the edge that the light crosses.
        let high: Vec<i32> = (j * BLOCK - LIT..(j + 1) * BLOCK).flat_map(|y| (i * BLOCK - LIT..(i + 1) * BLOCK).map(move |x| (x * 2 + right, y * 2 + down)))
            .map(|(x, y)| noise(x, y, 32, 2, 101) * 2 + noise(x, y, 16, 2, 103)).collect();
        (LIT..WIDE).flat_map(|y| (LIT..WIDE).map(move |x| (x, y))).map(|(x, y)| {
            let here = high[(y * WIDE + x) as usize];
            let slope = here - high[((y - LIT) * WIDE + x - LIT) as usize];
            if slope > 104 && (430..620).contains(&here) { return if slope > 128 { 14 } else { 12 }; }
            (6 + (here - 384) / 130 + slope / 26).clamp(1, 10) as u8
        }).collect()
    })
}
fn slime_sways(frame: u32) -> (usize, (i32, i32)) {
    // Half pixels, of a circle ten pixels wide.
    let by = |turn: i32| (sin(turn) * 10 + 128).div_euclid(256);
    let (right, down) = (by(turn(frame)), by(turn(frame) + 64));
    ((right.rem_euclid(2) + down.rem_euclid(2) * 2) as usize, (right.div_euclid(2), down.div_euclid(2)))
}

/// The cells that a canvas has at most one bubble in each, by the side of one.
pub const BUBBLES: i32 = 32;
/// A bubble: it swells, shines, and bursts, and then a ring goes outward and fades. `shape` is its
/// place in the row of all shapes that there are.
pub struct Bubble { pub x: i32, pub y: i32, pub shape: usize }
/// The radius of the largest bubble or ring.
pub const LARGEST: i32 = 14;
/// Each radius as a bubble, as a bright ring, and as a faint one.
pub const SHAPES: usize = 3 * (LARGEST as usize + 1);
/// Each second cell of each second row is one of four layers, so that no two bubbles of a layer
/// meet; where two of different layers do, the later layer's lies above.
pub const LAYERS: i32 = 4;
/// The cells of a layer among those in the columns `across` and the rows `down`.
pub fn cells(layer: i32, across: RangeInclusive<i32>, down: RangeInclusive<i32>) -> impl Iterator<Item = (i32, i32)> {
    down.filter(move |j| j & 1 == layer / 2).flat_map(move |j| across.clone().filter(move |i| i & 1 == layer % 2).map(move |i| (i, j)))
}
/// The bubble of the cell `(i, j)` of the canvas at a moment.
pub fn bubble(i: i32, j: i32, frame: u32) -> Option<Bubble> {
    let h = hash(i, j, 97) as i32;
    if h >> 19 & 7 == 0 { return None; }
    let age = (turn(frame) + (h & 255)).rem_euclid(256);
    let full = 4 + (h >> 8 & 7);
    let (x, y) = (i * BUBBLES + 9 + (h >> 11 & 15), j * BUBBLES + 13 + (h >> 15 & 15) - age / 28);
    let shape = match age {
        ..212 => (full * (24 + age.min(168)) / 192).max(2) * 3,
        212..226 => (full + (age - 212) / 9) * 3 + 1,
        226..240 => (full + (age - 212) / 9) * 3 + 2,
        _ => return None,
    };
    Some(Bubble { x, y, shape: shape as usize })
}
/// How far a shape reaches from its middle.
pub fn radius(shape: usize) -> i32 { (shape / 3) as i32 }
/// The level of a shape's pixel at that distance from its middle.
pub fn shape_at(shape: usize, dx: i32, dy: i32) -> Option<u8> {
    let (r, far) = (radius(shape), dx * dx + dy * dy);
    if shape % 3 > 0 { return ((far - r * r).abs() <= r).then_some(if shape % 3 == 1 { 12 } else { 9 }); }
    if far > r * r + r { return None; }
    // Its shine at the upper left, its dark rim, and the light it lets through below.
    let (sx, sy) = (dx + r * 2 / 5, dy + r * 2 / 5);
    Some(if sx * sx + sy * sy <= r * r / 13 + 1 { 15 }
        else if far > (r - 1) * (r - 1) { if dx + dy > 0 { 1 } else { 3 } }
        else { (9 + (dx + dy) * 3 / (2 * r)).clamp(7, 12) as u8 })
}
const SLIME_RAMP: [(u16, Color); 16] = [
    (120, [0; 3]), (138, [0; 3]), (168, [0; 3]), (192, [4; 3]), (216, [8; 3]), (236, [12; 3]), (252, [14; 3]), (256, [30; 3]),
    (256, [48; 3]), (256, [68; 3]), (256, [90; 3]), (256, [114; 3]), (256, [142; 3]), (256, [172; 3]), (256, [206; 3]), (256, [244; 3]),
];
