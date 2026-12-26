//! What moves on the canvas. The canvas holds a material's number for each of its pixels and the
//! color it was painted with; how the pixel looks is a function of its place, of that color, and of
//! the time, computed for the screen and never kept.
//!
//! A material is one entry in `MATERIALS` and one function, which draws a square tile at any of the
//! `FRAMES` moments of a loop as a level for each pixel. The tile repeats over the canvas without a
//! seam, and the loop over time, and the material's `ramp` gives a level its color. A material
//! knows nothing of the shape it fills.
use super::{alloc::{boxed::Box, vec::Vec}, textures::{hash, isqrt, noise}, Color};

pub const LAVA: u8 = 1;
pub const SLIME: u8 = 2;
/// The materials, by number less one: 0 on the canvas is a pixel that stays as it is.
pub const MATERIALS: [Material; 2] = [
    Material { color: Some([232, 84, 20]), side: 256, tile: lava, ramp: &LAVA_RAMP },
    Material { color: None, side: 128, tile: slime, ramp: &SLIME_RAMP },
];
/// The moments of a loop, and how long each shows.
pub const FRAMES: u32 = 128;
pub const FRAME_MS: u64 = 33;

pub struct Material {
    /// Its color whatever the color chosen, for one that has its own.
    color: Option<Color>,
    /// The side of its tile, in pixels.
    pub side: i32,
    /// Makes what draws the tile at a moment, row by row.
    tile: fn() -> Tile,
    /// Each level's strength of 256 of the base color, and what is added to it.
    ramp: &'static [(u16, Color)],
}
/// It keeps what is the same at each moment.
pub type Tile = Box<dyn Fn(u32) -> Vec<u8>>;
impl Material {
    pub fn levels(&self) -> usize { self.ramp.len() }
    pub fn tile(&self) -> Tile { (self.tile)() }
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

/// Each place of a tile, row by row.
fn places(side: i32) -> impl Iterator<Item = (i32, i32)> { (0..side).flat_map(move |y| (0..side).map(move |x| (x, y))) }
/// A moment as 256ths of the loop.
fn turn(frame: u32) -> i32 { (frame % FRAMES * 256 / FRAMES) as i32 }

/// Dark crust in plates that drift, and between them cracks that glow, brighter and dimmer.
fn lava() -> Tile {
    const SIDE: i32 = 256;
    const PLATE: i32 = 32;
    const ACROSS: i32 = SIDE / PLATE;
    /// A place, in eighths of a pixel, moved a little so that the cracks wander; the heat that comes
    /// by there, and how rough the crust is.
    struct Spot { x: i32, y: i32, heat: i32, rough: i32 }
    let spots: Vec<Spot> = places(SIDE).map(|(x, y)| {
        let warp = |seed: u32| (noise(x, y, (16, 16), Some((16, 16)), seed) - 128) / 16 + (noise(x, y, (8, 8), Some((32, 32)), seed + 1) - 128) / 32;
        let rough = noise(x, y, (4, 4), Some((64, 64)), 83) + (hash(x, y, 89) & 63) as i32;
        Spot { x: (x + warp(67)) * 8, y: (y + warp(71)) * 8, heat: noise(x, y, (32, 32), Some((8, 8)), 79), rough: rough / 40 }
    }).collect();
    Box::new(move |frame| {
        let turn = turn(frame);
        // The plates' middles; each goes round its own small circle. The ones beyond the tile's
        // edges are those of the other side.
        let plates: Vec<(i32, i32, i32)> = (-2..ACROSS + 2).flat_map(|j| (-2..ACROSS + 2).map(move |i| (i, j))).map(|(i, j)| {
            let h = hash(i.rem_euclid(ACROSS), j.rem_euclid(ACROSS), 73) as i32;
            let phase = (h >> 10 & 255) + if h >> 18 & 1 == 0 { turn } else { -turn };
            (i * PLATE * 8 + 48 + (h & 31) * 5 + sin(phase + 64) * 34 / 256, j * PLATE * 8 + 48 + (h >> 5 & 31) * 5 + sin(phase) * 34 / 256, h >> 19 & 7)
        }).collect();
        spots.iter().map(|spot| {
            let (cx, cy) = (spot.x.div_euclid(PLATE * 8), spot.y.div_euclid(PLATE * 8));
            // The two nearest plates: the crack is where they are equally far.
            let (mut first, mut second, mut plate) = (i32::MAX, i32::MAX, 0);
            for j in cy - 1..=cy + 1 {
                let row = ((j + 2) * (ACROSS + 4) + cx + 1) as usize;
                for &(mx, my, kind) in &plates[row..row + 3] {
                    let d = (spot.x - mx) * (spot.x - mx) + (spot.y - my) * (spot.y - my);
                    if d < first { (second, first, plate) = (first, d, kind); } else if d < second { second = d; }
                }
            }
            let edge = isqrt(second) - isqrt(first);
            // A wave of heat that rolls along the cracks widens them as it passes.
            let glow = 46 + (sin(turn + spot.heat * 2) + 256) * 34 / 512;
            let (crust, top) = (LAVA_CRUST as i32, LAVA_RAMP.len() as i32 - 1);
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

/// A glossy skin that heaves slowly, and bubbles that swell under it, shine, and burst.
fn slime() -> Tile { Box::new(|frame| places(128).map(|(x, y)| slime_at(x, y, turn(frame))).collect()) }
fn slime_at(x: i32, y: i32, turn: i32) -> u8 {
    const CELL: i32 = 32;
    let bubble = (y.div_euclid(CELL) - 1..=y.div_euclid(CELL) + 1).flat_map(|j| (x.div_euclid(CELL) - 1..=x.div_euclid(CELL) + 1).map(move |i| (i, j)))
        .find_map(|(i, j)| {
            let h = hash(i.rem_euclid(4), j.rem_euclid(4), 97) as i32;
            let age = (turn + (h & 255)).rem_euclid(256);
            let full = 4 + (h >> 8 & 7);
            let (dx, dy) = (x - i * CELL - 9 - (h >> 11 & 15), y - j * CELL - 13 - (h >> 15 & 15) + age / 28);
            let far = dx * dx + dy * dy;
            if age >= 212 {
                // It has burst: a ring goes outward and fades.
                let r = full + (age - 212) / 9;
                return ((far - r * r).abs() <= r && age < 240).then_some(if age < 226 { 12 } else { 9 });
            }
            let r = (full * (24 + age.min(168)) / 192).max(2);
            if far > r * r + r { return None; }
            // Its shine at the upper left, its dark rim, and the light it lets through below.
            let (sx, sy) = (dx + r * 2 / 5, dy + r * 2 / 5);
            Some(if sx * sx + sy * sy <= r * r / 13 + 1 { 15 }
                else if far > (r - 1) * (r - 1) { if dx + dy > 0 { 1 } else { 3 } }
                else { (9 + (dx + dy) * 3 / (2 * r)).clamp(7, 12) as u8 })
        });
    if let Some(level) = bubble { return level; }
    // The skin: slow swells lit from the upper left, with a gloss where one faces the light.
    let sway = |at: i32, by: i32| (at + 128) * 16 + sin(turn + by) * 5 / 16;
    let swell = |x: i32, y: i32| noise(x, y, (32 * 16, 24 * 16 + 128), Some((4, 4)), 101) * 2 + noise(x + 200, y, (16 * 16, 16 * 16), Some((8, 8)), 103);
    let (sx, sy) = (sway(x, 0), sway(y, 64));
    let here = swell(sx, sy);
    let slope = here - swell(sx - 64, sy - 64);
    if slope > 104 && (430..620).contains(&here) { return if slope > 128 { 14 } else { 12 }; }
    (6 + (here - 384) / 130 + slope / 26).clamp(1, 10) as u8
}
const SLIME_RAMP: [(u16, Color); 16] = [
    (120, [0; 3]), (138, [0; 3]), (168, [0; 3]), (192, [4; 3]), (216, [8; 3]), (236, [12; 3]), (252, [14; 3]), (256, [30; 3]),
    (256, [48; 3]), (256, [68; 3]), (256, [90; 3]), (256, [114; 3]), (256, [142; 3]), (256, [172; 3]), (256, [206; 3]), (256, [244; 3]),
];
