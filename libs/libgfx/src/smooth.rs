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
    /// A caller's outline in a `w` x `h` box, named by `key`.
    Outline { key: u64, w: i32, h: i32 },
}

/// The shapes kept: one desktop's corners, controls and glyphs at two scales, and a file
/// list's icons.
const KEPT: usize = 96;

pub(super) struct Kept { shape: Shape, context: u64, image: Arc<AtlasGlyph> }

fn close(points: &[[f32; 2]], out: &mut Vec<LineSegment>) {
    for (i, a) in points.iter().enumerate() {
        let b = points[(i + 1) % points.len()];
        out.push(LineSegment { x0: a[0], y0: a[1], x1: b[0], y1: b[1] });
    }
}

impl Shape {
    fn size(self) -> (i32, i32) {
        match self {
            Shape::Disc(d) => (d, d),
            Shape::Cross { side, .. } | Shape::Dash { side, .. } => (side, side),
            Shape::Outline { w, h, .. } => (w, h),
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
            // The caller supplies its contours (`outline`).
            Shape::Outline { .. } => {}
        }
        out
    }

    /// The shape's coverage, kept for the current context.
    fn image(self) -> Result<Arc<AtlasGlyph>, Error> {
        self.image_of(|| self.outline())
    }

    /// The coverage of `segments()`, the shape's outline, kept under the shape's name.
    fn image_of(self, segments: impl FnOnce() -> Vec<LineSegment>) -> Result<Arc<AtlasGlyph>, Error> {
        let context = device::aside(|d| Ok(d.context.handle())).map_err(Error::Device)?;
        {
            let _held = scratch_lock()?;
            // SAFETY: the PID-tagged lock is held to the end of this block.
            let kept = unsafe { &mut *SCRATCH.shapes.get() };
            kept.retain(|k| k.context == context);
            if let Some(k) = kept.iter().find(|k| k.shape == self) { return Ok(k.image.clone()); }
        }
        let (w, h) = self.size();
        // Four times a glyph's limit: a symbol or an outline may be as large as a window of 7680 by 4320 pixels.
        let SentGlyph(image) = rasterizer::send_within(4 * rasterizer::MAX_RASTER_STEPS, &segments(), w as usize, h as usize, 0, 0)?;
        let image = Arc::new(image);
        let _held = scratch_lock()?;
        // SAFETY: the PID-tagged lock is held to the end of the function.
        let kept = unsafe { &mut *SCRATCH.shapes.get() };
        if kept.len() >= KEPT { kept.remove(0); }
        kept.push(Kept { shape: self, context, image: image.clone() });
        Ok(image)
    }

    fn draw(self, fb: &mut Surface, x: i32, y: i32, color: Color) {
        self.draw_of(fb, x, y, color, || self.outline());
    }

    fn draw_of(self, fb: &mut Surface, x: i32, y: i32, color: Color, segments: impl FnOnce() -> Vec<LineSegment>) {
        let (w, h) = self.size();
        if w <= 0 || h <= 0 || Box64::of(x, y, w, h).intersect(&fb.clip_box()).is_empty() { return; }
        match self.image_of(segments) {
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

/// Closed contours of points in the `w` x `h` pixel box at `(x, y)`, filled: contours wound
/// alike join, and one wound the other way cuts a hole. `key` names the outline at this size:
/// its coverage is kept, so `contours` runs only when the shape is not, and a key must give
/// the same contours each time it is used.
pub fn outline(fb: &mut Surface, key: u64, x: i32, y: i32, w: i32, h: i32,
    contours: impl FnOnce() -> Vec<Vec<[f32; 2]>>, color: Color) {
    Shape::Outline { key, w, h }.draw_of(fb, x, y, color, || {
        let mut out = Vec::new();
        for contour in contours() { if contour.len() > 2 { close(&contour, &mut out); } }
        out
    });
}

/// A modifier key's symbol (`crate::symbols`) in the `side`-pixel square at `(x, y)`,
/// stroked `weight` pixels wide.
pub fn symbol(fb: &mut Surface, x: i32, y: i32, side: i32, weight: i32, symbol: crate::symbols::Symbol, color: Color) {
    let key = 0x5E7B_0000_0000_0000u64 | (symbol as u64) << 32 | (weight as u64 & 0xffff) << 16 | (side as u64 & 0xffff);
    outline(fb, key, x, y, side, side, || crate::symbols::outline(symbol, side as f32, weight as f32), color);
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
    // Each corner is a quarter of one disc: its square's part of the whole disc's box.
    let corners: Vec<(Box64, Box64)> = [(x, y, 0, 0), (x + w - r, y, r, 0), (x, y + h - r, 0, r), (x + w - r, y + h - r, r, r)]
        .into_iter().filter_map(|(cx, cy, sx, sy)| {
            let b = Box64::of(cx, cy, r, r).intersect(&clip);
            (!b.is_empty()).then(|| (Box64::wide(cx as i64 - sx as i64, cy as i64 - sy as i64, 2 * r as i64, 2 * r as i64), b))
        }).collect();
    let disc = if corners.is_empty() { None } else {
        match Shape::Disc(2 * r).image() {
            Ok(image) => Some(image),
            Err(Error::Device(e)) => return fb.fail(e),
            Err(_) => None,
        }
    };
    fb.batch(|fb| {
        if !solid.is_empty() {
            work::add(solid.len() as u64);
            fb.submit(|c| c.solid(word(color), &solid));
        }
        if let Some(atlas) = disc.as_ref().and_then(|image| image.region.as_ref()) {
            let corners = corners.iter().map(|&(whole, visible)| (visible, atlas.params(whole, visible)));
            fb.draw(pipeline::COVERAGE, word(color), atlas.target.handle(), steps(pipeline::COVERAGE), corners);
        }
    });
    fb.mark(whole);
}
