//! Anti-aliased shapes. Like a glyph, each is an outline whose coverage the GPU rasterizes
//! (`coverage_spans`) and blends (`coverage`); the CPU computes only the outline. A shape's
//! coverage is kept, so drawing it again only blends.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// A disc of this diameter.
    Disc(i32),
    /// Two crossed strokes from corner to corner of a square.
    Cross { side: i32, weight: i32 },
    /// A level stroke across the middle of a square.
    Dash { side: i32, weight: i32 },
    /// A modifier key's symbol (`crate::symbols`), for menus' shortcuts.
    Symbol { symbol: crate::symbols::Symbol, side: i32, weight: i32 },
}

/// The shapes kept: one desktop's corners, controls, glyphs and the four modifier symbols at
/// two scales.
const KEPT: usize = 24;

pub(super) struct Kept { shape: Shape, context: u64, image: Arc<AtlasGlyph> }

fn close(points: &[[f32; 2]], out: &mut Vec<LineSegment>) {
    for (i, a) in points.iter().enumerate() {
        let b = points[(i + 1) % points.len()];
        out.push(LineSegment { x0: a[0], y0: a[1], x1: b[0], y1: b[1] });
    }
}

impl Shape {
    fn side(self) -> i32 {
        match self {
            Shape::Disc(d) => d,
            Shape::Cross { side, .. } | Shape::Dash { side, .. } | Shape::Symbol { side, .. } => side,
        }
    }

    /// The outline in its square, its contours wound the same way: crossing strokes join.
    fn outline(self) -> Vec<LineSegment> {
        let mut out = Vec::new();
        match self {
            Shape::Disc(d) => {
                // 64 chords: within a twentieth of a pixel of a circle 80 pixels across.
                const STEPS: usize = 64;
                const COS: f32 = 0.995_184_7;
                const SIN: f32 = 0.098_017_14;
                let r = d as f32 / 2.0;
                let mut at = [r, 0.0f32];
                let points: Vec<[f32; 2]> = (0..STEPS).map(|_| {
                    let point = [r + at[0], r + at[1]];
                    at = [at[0] * COS - at[1] * SIN, at[0] * SIN + at[1] * COS];
                    point
                }).collect();
                close(&points, &mut out);
            }
            Shape::Dash { side, weight } => {
                let (side, half) = (side as f32, weight as f32 / 2.0);
                let (top, bottom) = (side / 2.0 - half, side / 2.0 + half);
                close(&[[0.0, top], [side, top], [side, bottom], [0.0, bottom]], &mut out);
            }
            Shape::Cross { side, weight } => {
                // Half the stroke's width along each axis: weight / (2 * sqrt 2).
                let h = weight as f32 * 0.353_553_4;
                let (a, b) = (h, side as f32 - h);
                close(&[[a + h, a - h], [b + h, b - h], [b - h, b + h], [a - h, a + h]], &mut out);
                close(&[[b + h, a + h], [a + h, b + h], [a - h, b - h], [b - h, a - h]], &mut out);
            }
            Shape::Symbol { symbol, side, weight } => {
                for polygon in crate::symbols::outline(symbol, side as f32, weight as f32) {
                    close(&polygon, &mut out);
                }
            }
        }
        out
    }

    /// The shape's coverage, kept for the current context.
    fn image(self) -> Result<Arc<AtlasGlyph>, Error> {
        let context = device::with(|d| Ok(d.context.handle())).map_err(Error::Device)?;
        {
            let _held = scratch_lock()?;
            // SAFETY: the PID-tagged lock is held to the end of this block.
            let kept = unsafe { &mut *SCRATCH.shapes.get() };
            kept.retain(|k| k.context == context);
            if let Some(k) = kept.iter().find(|k| k.shape == self) { return Ok(k.image.clone()); }
        }
        let side = self.side() as usize;
        let SentGlyph(image) = rasterizer::send(&self.outline(), side, side, 0, 0)?;
        let image = Arc::new(image);
        let _held = scratch_lock()?;
        // SAFETY: the PID-tagged lock is held to the end of the function.
        let kept = unsafe { &mut *SCRATCH.shapes.get() };
        if kept.len() >= KEPT { kept.remove(0); }
        kept.push(Kept { shape: self, context, image: image.clone() });
        Ok(image)
    }

    fn draw(self, fb: &mut Surface, x: i32, y: i32, color: Color) {
        let side = self.side();
        if side <= 0 || Box64::of(x, y, side, side).intersect(&fb.clip_box()).is_empty() { return; }
        match self.image() {
            Ok(image) => draw_atlas(fb, &image, x as i64, y as i64, color),
            Err(Error::Device(e)) => fb.fail(e),
            Err(_) => {}
        }
    }
}

/// A disc `d` pixels across, its square's corner at `(x, y)`.
pub fn disc(fb: &mut Surface, x: i32, y: i32, d: i32, color: Color) {
    Shape::Disc(d).draw(fb, x, y, color);
}

/// Two crossed strokes `weight` pixels wide in the `side`-pixel square at `(x, y)`.
pub fn cross(fb: &mut Surface, x: i32, y: i32, side: i32, weight: i32, color: Color) {
    Shape::Cross { side, weight }.draw(fb, x, y, color);
}

/// A level stroke `weight` pixels thick across the middle of the `side`-pixel square at `(x, y)`.
pub fn dash(fb: &mut Surface, x: i32, y: i32, side: i32, weight: i32, color: Color) {
    Shape::Dash { side, weight }.draw(fb, x, y, color);
}

/// A modifier key's symbol in the `side`-pixel square at `(x, y)`, stroked `weight` pixels wide.
pub fn symbol(fb: &mut Surface, x: i32, y: i32, side: i32, weight: i32, symbol: crate::symbols::Symbol, color: Color) {
    Shape::Symbol { symbol, side, weight }.draw(fb, x, y, color);
}

/// `(x, y, w, h)` with corners of radius `r`, at most half of either side: its straight
/// parts and its four corners in one submission.
pub fn rounded_rect(fb: &mut Surface, x: i32, y: i32, w: i32, h: i32, r: i32, color: Color) {
    let clip = fb.clip_box();
    let whole = Box64::of(x, y, w, h);
    if w <= 0 || h <= 0 || whole.intersect(&clip).is_empty() { return; }
    let r = r.min(w / 2).min(h / 2).max(0);
    let parts = [Box64::of(x, y + r, w, h - 2 * r), Box64::of(x + r, y, w - 2 * r, r), Box64::of(x + r, y + h - r, w - 2 * r, r)];
    let solid: Vec<[i32; 4]> = parts.iter().map(|b| b.intersect(&clip)).filter(|b| !b.is_empty()).map(|b| b.corners()).collect();
    // Each corner is a quarter of one disc: its square, and that square's place in the disc.
    let corners: Vec<([i32; 4], i32, i32)> = [(x, y, 0, 0), (x + w - r, y, r, 0), (x, y + h - r, 0, r), (x + w - r, y + h - r, r, r)]
        .into_iter().filter_map(|(cx, cy, sx, sy)| {
            let b = Box64::of(cx, cy, r, r).intersect(&clip);
            let rect = b.corners();
            (!b.is_empty()).then(|| (rect, sx + rect[0] - cx, sy + rect[1] - cy))
        }).collect();
    let disc = if corners.is_empty() { None } else {
        match Shape::Disc(2 * r).image() {
            Ok(image) => Some(image),
            Err(Error::Device(e)) => return fb.fail(e),
            Err(_) => None,
        }
    };
    work::add((solid.len() + corners.len()) as u64);
    fb.submit(|c| {
        if !solid.is_empty() { c.solid(word(color), &solid); }
        if let Some(atlas) = disc.as_ref().and_then(|image| image.region.as_ref()) {
            let instances: Vec<Instance> = corners.iter().map(|&(rect, sx, sy)| {
                instance(rect, &[rect[0], rect[1], atlas.x as i32 + sx, atlas.y as i32 + sy, 1])
            }).collect();
            c.draw(pipeline::COVERAGE, word(color), atlas.target.handle(), 0, 0, &instances);
        }
    });
    fb.mark(whole);
}
