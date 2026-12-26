//! The textures that a tool can paint with in place of a plain color. A still texture's pixel is an
//! integer function of the texture, the color chosen, and the place on the canvas, and of nothing
//! else: every side of a shared drawing computes the same bytes, and strokes side by side join
//! without a seam. What moves (`Texture::material`) is painted in its base color, and
//! `super::materials` says how it looks from one moment to the next.
use super::{materials, Color, Vec};
use core::ops::Range;
use std::sync::Mutex;

/// The textures in the order the panel shows them. A texture's number, which a session and a saved
/// drawing carry, is its place here: a new one goes at the end.
pub const TEXTURES: [Texture; 11] = [
    Texture { name: "Plain", look: Look::Still(|_, _, c| c) },
    Texture { name: "Crayon", look: Look::Grain(crayon) },
    Texture { name: "Chalk", look: Look::Grain(chalk) },
    Texture { name: "Spray paint", look: Look::Spray(spray) },
    Texture { name: "Bricks", look: Look::Still(bricks) },
    Texture { name: "Stripes", look: Look::Still(stripes) },
    Texture { name: "Dots", look: Look::Still(dots) },
    Texture { name: "Grass", look: Look::Still(grass) },
    Texture { name: "Wood", look: Look::Still(wood) },
    Texture { name: "Lava", look: Look::Moves(materials::LAVA) },
    Texture { name: "Slime", look: Look::Moves(materials::SLIME) },
];
const PLAIN: u8 = 0;

pub struct Texture { pub name: &'static str, look: Look }
type Shade = fn(i32, i32, Color) -> Color;
enum Look {
    /// It covers what it paints.
    Still(Shade),
    /// A stroke of it leaves specks of the paper bare; an area filled with it has none.
    Grain(Shade),
    /// Grain that also thins out toward the edge of a wider brush.
    Spray(Shade),
    /// A number in `materials::MATERIALS`.
    Moves(u8),
}

/// What a tool paints with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paint { pub texture: u8, pub color: Color }
impl Paint {
    pub fn plain(color: Color) -> Self { Self { texture: PLAIN, color } }
    /// The paint that leaves such a material in such a color.
    pub fn moving(material: u8, color: Color) -> Option<Self> {
        (0..TEXTURES.len() as u8).map(|texture| Self { texture, color }).find(|paint| material != 0 && paint.material() == material)
    }
    pub fn is_plain(&self) -> bool { self.texture == PLAIN }
    fn look(&self) -> &'static Look { &TEXTURES[usize::from(self.texture).min(TEXTURES.len() - 1)].look }
    /// The material it leaves on the canvas; 0 for one that does not move.
    pub fn material(&self) -> u8 { if let Look::Moves(material) = self.look() { *material } else { 0 } }
    /// An area filled with it as `Canvas::seen` finds it.
    pub fn seen(&self) -> (Self, u8) { let material = self.material(); (if material == 0 { *self } else { Self::plain(self.fill(0, 0)) }, material) }
    /// The one color of an area filled with it, unless that differs from place to place.
    pub fn solid(&self) -> Option<Color> { (self.is_plain() || self.material() != 0).then(|| self.fill(0, 0)) }
    /// Whether a line of it thins out toward its edge, so that a pixel shows by its distance (`shows`).
    pub fn thins(&self) -> bool { matches!(self.look(), Look::Spray(_)) }
    /// How far from its path a line of that width reaches, doubled.
    pub fn reach(&self, width: i32) -> i32 { if self.thins() { 2 * width + 2 } else { width } }
    /// Whether a line of it leaves specks of the paper bare.
    pub fn leaves_specks(&self) -> bool { matches!(self.look(), Look::Grain(_) | Look::Spray(_)) }
    /// Whether it leaves the paper bare at `(x, y)`, however wide the line is.
    pub fn leaves(&self, x: i32, y: i32) -> bool { self.leaves_specks() && bare(x, y) }
    /// The pixel at `(x, y)` of an area filled with it.
    pub fn fill(&self, x: i32, y: i32) -> Color {
        match self.look() {
            Look::Still(shade) => shade(x, y, self.color),
            Look::Grain(shade) | Look::Spray(shade) => if bare(x, y) { tint(self.color, 150) } else { shade(x, y, self.color) },
            Look::Moves(material) => materials::base(*material, self.color),
        }
    }
    /// The color of an area filled with it that is seen from so far off that no pattern shows: the mean of it all.
    pub fn mean(&self) -> Color {
        /// Of the paints that were asked for, which are a few.
        static KNOWN: Mutex<Vec<(Paint, Color)>> = Mutex::new(Vec::new());
        if let Some(color) = self.solid() { return color; }
        let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, color)) = known.iter().find(|(paint, _)| paint == self) { return *color; }
        const SIDE: i32 = 120;
        let mut sum = [0u32; 3];
        for y in 0..SIDE { for x in 0..SIDE { for (all, one) in sum.iter_mut().zip(self.fill(x, y)) { *all += u32::from(one); } } }
        let color = sum.map(|all| (all / (SIDE * SIDE) as u32) as u8);
        if known.len() >= 256 { known.clear(); }
        known.push((*self, color));
        color
    }
    /// Whether a line of that width that thins out shows at `(x, y)`, `far` the square of its distance
    /// from the path, doubled: it is solid in the middle, and down to a stray drop at the edge.
    pub fn shows(&self, x: i32, y: i32, far: i64, width: i32) -> bool {
        let (core, reach) = (i64::from(width).pow(2), i64::from(self.reach(width)).pow(2));
        if far <= core { return !bare(x, y); }
        let part = (reach - far) * 256 / (reach - core).max(1);
        i64::from(hash(x, y, 31) & 255) * 256 < part * part
    }
}
/// The color of the outline round an area filled with `paint`: a darker shade of it, or on a color
/// with no room below it a lighter one.
pub fn edge(paint: Paint) -> Color {
    deep(if paint.material() == 0 { paint.color } else { paint.fill(0, 0) }, 116)
}

/// A well-mixed number for a place.
pub fn hash(x: i32, y: i32, seed: u32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ seed.wrapping_mul(0xC2B2_AE3D);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    h ^ (h >> 15)
}
/// Smooth noise of 0 to 255 whose bumps are about `w` by `h` pixels.
fn noise(x: i32, y: i32, size: (i32, i32), seed: u32) -> i32 { noise_on(x, y, size, seed, |i, j| (i, j)) }
/// The same on a tile that repeats: `fold` finds the cell on it that lies at another one's place.
pub fn noise_on(x: i32, y: i32, (w, h): (i32, i32), seed: u32, fold: impl Fn(i32, i32) -> (i32, i32)) -> i32 {
    let (cx, cy) = (x.div_euclid(w), y.div_euclid(h));
    let ease = |part: i32, of: i32| { let t = part * 256 / of; t * t / 256 * (768 - 2 * t) / 256 };
    let (tx, ty) = (ease(x.rem_euclid(w), w), ease(y.rem_euclid(h), h));
    let at = |i: i32, j: i32| {
        let (i, j) = fold(cx + i, cy + j);
        (hash(i, j, seed) & 255) as i32
    };
    let row = |j: i32| at(0, j) * (256 - tx) + at(1, j) * tx;
    (row(0) * (256 - ty) + row(1) * ty) >> 16
}

fn mix(c: Color, to: u8, part: i32) -> Color {
    c.map(|v| (i32::from(v) + (i32::from(to) - i32::from(v)) * part / 256) as u8)
}
/// Lighter by `part` of 256 of the way to white.
pub fn tint(c: Color, part: i32) -> Color { mix(c, 255, part) }
/// Darker by `part` of 256 of the way to black.
pub fn shadow(c: Color, part: i32) -> Color { mix(c, 0, part) }
fn luma([r, g, b]: Color) -> i32 { (i32::from(r) * 77 + i32::from(g) * 150 + i32::from(b) * 29) / 256 }
/// A darker shade, or on a color with no room below it a lighter one.
fn deep(c: Color, part: i32) -> Color { if luma(c) < 56 { tint(c, part * 3 / 4) } else { shadow(c, part) } }
/// A lighter shade, or on a color with no room above it a darker one.
fn pale(c: Color, part: i32) -> Color { if luma(c) > 224 { shadow(c, part * 2 / 5) } else { tint(c, part) } }

/// The specks that a stroke leaves bare: never two side by side, so that a fill beside a stroke
/// cannot leak through it.
fn bare(x: i32, y: i32) -> bool {
    let h = hash(x, y, 7);
    [(1, 0), (-1, 0), (0, 1), (0, -1)].iter().all(|&(dx, dy)| hash(x + dx, y + dy, 7) < h) && noise(x + y, y - x, (17, 3), 11) + noise(x, y, (3, 3), 12) / 2 < 170
}

/// Wax over rough paper, in strokes that lean.
fn crayon(x: i32, y: i32, c: Color) -> Color {
    let streak = noise(x + y, y - x, (19, 3), 13);
    let tooth = noise(x, y, (3, 2), 17);
    match streak * 3 + tooth {
        ..=230 => pale(c, 78),
        231..=330 => pale(c, 36),
        690.. => deep(c, 44),
        _ => c,
    }
}
/// Soft and dusty: grains of three strengths of the color.
fn chalk(x: i32, y: i32, c: Color) -> Color {
    let cloud = noise(x, y, (13, 6), 19);
    let grain = (hash(x, y, 23) & 255) as i32;
    match cloud * 2 + grain {
        ..=240 => pale(c, 150),
        241..=330 => pale(c, 104),
        331..=430 => pale(c, 54),
        _ => c,
    }
}
/// Fine drops, some of them darker.
fn spray(x: i32, y: i32, c: Color) -> Color {
    match hash(x, y, 29) & 255 {
        0..=43 => pale(c, 70),
        44..=66 => deep(c, 48),
        _ => c,
    }
}
/// Courses of bricks, each half a brick on from the one below it, in pale mortar.
fn bricks(x: i32, y: i32, c: Color) -> Color {
    const W: i32 = 20;
    const H: i32 = 10;
    let (course, v) = (y.div_euclid(H), y.rem_euclid(H));
    let along = x + course.rem_euclid(2) * W / 2;
    let (brick, u) = (along.div_euclid(W), along.rem_euclid(W));
    if v >= H - 2 || u >= W - 2 { return pale(c, 168); }
    let face = match hash(brick, course, 37) % 5 { 0 => deep(c, 40), 1 => pale(c, 34), _ => c };
    if v == H - 3 || u == W - 3 { deep(face, 60) }
    else if v == 0 { pale(face, 56) }
    else if hash(x, y, 41) % 11 == 0 { deep(face, 26) }
    else { face }
}
/// Slanted bands, as on a candy cane.
fn stripes(x: i32, y: i32, c: Color) -> Color { if (x + y).rem_euclid(16) < 8 { c } else { pale(c, 150) } }
/// Round spots in staggered rows.
fn dots(x: i32, y: i32, c: Color) -> Color {
    let row = y.div_euclid(8);
    let (u, v) = ((x + row.rem_euclid(2) * 8).rem_euclid(16) * 2 - 15, y.rem_euclid(8) * 2 - 7);
    if u * u + v * v <= 46 { pale(c, 176) } else { c }
}
/// Blades that lean each their own way, the near ones over the far ones.
fn grass(x: i32, y: i32, c: Color) -> Color {
    // A blade stands on every fourth column of every sixth row, give or take, and is at most 17 high.
    let row = y.div_euclid(6);
    for j in (row..=row + 3).rev() {
        let column = x.div_euclid(4);
        for i in column - 2..=column + 2 {
            let h = hash(i, j, 43) as i32;
            let (root, foot) = (i * 4 + (h & 3), j * 6 + (h >> 2 & 7));
            let (tall, lean) = (9 + (h >> 5 & 7), (h >> 8 & 15) - 7);
            let up = foot - y;
            if !(0..=tall).contains(&up) { continue; }
            // It bends more toward its tip, where it is one pixel wide.
            let at = root + lean * up * up / (tall * tall);
            let wide = if up * 3 < tall * 2 { 2 } else { 1 };
            if !(at..at + wide).contains(&x) { continue; }
            let tone = (h >> 12 & 3) * 14;
            return if up * 4 > tall * 3 { pale(c, 92 + tone) } else if up * 2 > tall { pale(c, 28 + tone) } else if up * 5 > tall { c } else { deep(c, 44) };
        }
    }
    deep(c, 92)
}
/// Boards with a grain that runs along them and parts round a knot.
fn wood(x: i32, y: i32, c: Color) -> Color {
    const BOARD: i32 = 24;
    let (board, v) = (y.div_euclid(BOARD), y.rem_euclid(BOARD));
    let along = x + (hash(board, 0, 47) & 127) as i32;
    // Each board ends somewhere along its row.
    let (length, end) = (120, along.rem_euclid(120));
    if v == BOARD - 1 || end == length - 1 { return deep(c, 132); }
    if v == 0 { return pale(c, 48); }
    let plank = hash(board, along.div_euclid(length), 53) as i32;
    // The grain lies round the knot as rings, far longer than they are wide.
    let (kx, ky) = (24 + (plank & 63), 6 + (plank >> 6 & 7));
    let (dx, dy) = ((end - kx) * 3 / 8, v - ky);
    let away = isqrt(dx * dx + dy * dy);
    if away <= 1 { return deep(c, 128); }
    let ring = (away * 11 + v * 7 + noise(along, y, (26, 9), 59) / 4 + noise(along, y, (7, 2), 61) / 12).rem_euclid(44);
    // One board in two is a little darker.
    match ring { 0..=7 => deep(c, 74), 8..=15 => deep(c, 34), 26..=32 => pale(c, 26), 33.. if plank >> 9 & 1 == 1 => deep(c, 16), _ => c }
}
pub fn isqrt(n: i32) -> i32 {
    let (mut root, mut bit, mut rest) = (0, 1 << 14, n.max(0));
    while bit > 0 {
        let next = (root << 1 | bit) * bit;
        if next <= rest { rest -= next; root |= bit; }
        bit >>= 1;
    }
    root
}

/// How far round a pixel `guess` looks.
pub const NEAR: i32 = 9;
/// What fills the area round `(x, y)`: the paint of the few that could have left the pixel there
/// that accounts for the most of what is near it. A plain color wins a tie.
pub fn guess((across, down): (Range<i32>, Range<i32>), pixel: impl Fn(i32, i32) -> Color, (x, y): (i32, i32)) -> Paint {
    let near = |at: i32, all: &Range<i32>| (at - NEAR).max(all.start)..(at + NEAR + 1).min(all.end);
    let (columns, rows) = (near(x, &across), near(y, &down));
    let near: Vec<(i32, i32, Color)> = rows.flat_map(|j| columns.clone().map(move |i| (i, j))).map(|(i, j)| (i, j, pixel(i, j))).collect();
    let pressed = pixel(x, y);
    let mut colors: Vec<Color> = near.iter().map(|n| n.2).collect();
    colors.sort_unstable();
    colors.dedup();
    let fits = |paint: &Paint| near.iter().filter(|&&(i, j, c)| paint.fill(i, j) == c).count();
    let mut best = Paint::plain(pressed);
    let mut most = fits(&best);
    for texture in (1..TEXTURES.len() as u8).filter(|&t| Paint { texture: t, color: pressed }.material() == 0) {
        for &color in &colors {
            let paint = Paint { texture, color };
            if paint.fill(x, y) != pressed { continue; }
            let n = fits(&paint);
            if n > most { (best, most) = (paint, n); }
        }
    }
    best
}
