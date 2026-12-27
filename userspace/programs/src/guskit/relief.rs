//! The light on slime and lava while they flow. Where they bunch up they stand higher, and where they are pulled apart they
//! are thin (`Field::thick`). So a wave has a bright side toward the light, which comes from the upper left as it does for
//! the skin itself, and a dark one behind it. It stays where the light is, and what flows passes under it. Thin slime lets
//! more light through, thin lava glows from below, and lava that is pushed together is dark with crust. At rest there is
//! none of it.
//!
//! It is drawn as soft spots, `APART` pixels from each other, that add up to a smooth surface. Their pictures are one table
//! that the program holds, and the graphics card lays them over what flows.
use super::{lattice::V, libgfx::{blit::{blit_over_parts, Texture}, surface::Format}, Clip, Point, Surface};
use bgl::DeclaredFixture;

/// How far the spots are from each other, and how wide one is.
pub const APART: i32 = 24;
const WIDE: usize = 3 * APART as usize;
/// How strong the spots can be, from 1, and their colors: light, shade, and a glow.
const STEPS: usize = 6;
const COLORS: [([u8; 3], u32); 3] = [([255, 255, 255], 84), ([8, 8, 4], 120), ([255, 84, 6], 190)];
const LONG: usize = WIDE * WIDE * STEPS * COLORS.len() * 4;
#[allow(long_running_const_eval)]
static SPOTS: [u8; LONG] = spots();
const fn spots() -> [u8; LONG] {
    // A bump of three parts, of which those beside each other add up to 1 everywhere; here of 2048.
    let (mut bump, mut i) = ([0u32; WIDE], 0);
    while i < WIDE {
        let n = WIDE as i32 / 3;
        let at = 2 * i as i32 + 1 - 3 * n;
        let far = if at < 0 { -at } else { at };
        bump[i] = (if far < n { 3 * n * n - at * at } else { (3 * n - far) * (3 * n - far) / 2 } * 512 / (n * n)) as u32;
        i += 1;
    }
    let (mut table, mut y) = ([0; LONG], 0);
    while y < WIDE {
        let mut n = 0;
        while n < STEPS * COLORS.len() {
            let ([r, g, b], most) = COLORS[n / STEPS];
            let mut x = 0;
            while x < WIDE {
                let alpha = (bump[x] * bump[y] / 2048 * most * (n % STEPS + 1) as u32 / STEPS as u32 + 1024) / 2048;
                let i = (y * WIDE * STEPS * COLORS.len() + n * WIDE + x) * 4;
                table[i] = (b as u32 * alpha / 255) as u8;
                table[i + 1] = (g as u32 * alpha / 255) as u8;
                table[i + 2] = (r as u32 * alpha / 255) as u8;
                table[i + 3] = alpha as u8;
                x += 1;
            }
            n += 1;
        }
        y += 1;
    }
    table
}

/// How it looks at a place: how thick it is there, more than at rest or less, and how much that rises away from the light.
#[derive(Clone, Copy, Default)]
pub struct Swell { pub thick: f32, pub rise: f32 }
/// The light, the shade, and the glow of a material there, each from 0 to 1.
fn look(lava: bool, Swell { thick, rise }: Swell) -> [f32; 3] {
    // A place gets light or shade, not both, which would make it gray.
    let light = if lava { rise * 0.35 - thick.max(0.0) * 0.6 } else { rise * 1.2 - thick * 0.35 };
    [light.max(0.0), (-light).max(0.0), if lava { (-thick * 0.8).max(0.0) } else { 0.0 }]
}

#[derive(Default)]
pub struct Relief { spots: Option<Texture> }
impl Relief {
    /// Light a part of what flows, on a surface that has its first pixel at `origin`. `swell` says how it stands at a place.
    pub fn draw(&mut self, fb: &mut Surface, lava: bool, part: Clip, origin: Point, swell: impl Fn(V) -> Swell) -> Result<(), String> {
        let spots = match &mut self.spots { Some(spots) => spots, none => none.insert(Texture::from_fixture(DeclaredFixture::table(&SPOTS), WIDE * STEPS * COLORS.len(), WIDE, Format::BGRA_PREMULTIPLIED).map_err(|e| format!("light: {e}"))?) };
        let first = |at: i32| at.div_euclid(APART) - 1;
        let mut copies: [Vec<(Clip, Point)>; 3] = Default::default();
        for (i, j) in (first(part.y)..=first(part.y + part.h) + 2).flat_map(|j| (first(part.x)..=first(part.x + part.w) + 2).map(move |i| (i, j))) {
            let shows = look(lava, swell([(i * APART + APART / 2) as f32, (j * APART + APART / 2) as f32]));
            for (n, much) in shows.into_iter().enumerate() {
                let step = (much.min(1.0) * STEPS as f32).round() as i32;
                if step == 0 { continue; }
                let at = Clip::new((i - 1) * APART + origin.0, (j - 1) * APART + origin.1, WIDE as i32, WIDE as i32);
                copies[n].push((at, (((n * STEPS) as i32 + step - 1) * WIDE as i32, 0)));
            }
        }
        // One spot over another waits for that, so those that do not meet go together: every third one across and down.
        let turn = |v: i32| v.div_euclid(APART).rem_euclid(3);
        for mut copies in copies {
            copies.sort_by_key(|(r, _)| (turn(r.y - origin.1), turn(r.x - origin.0)));
            blit_over_parts(fb, spots, &copies);
        }
        Ok(())
    }
}
