//! Shapes (docs/gui/breengel.md section 5): each primitive clips its bounding box against the
//! surface and the clip in i64, emits no instance when that is empty, and otherwise one instance
//! of its profile pipeline over the visible box (four `solid` rectangles for `draw_rect`).
//! The device evaluates each pixel's membership by the closed forms of gpu.md section 1.5.1,
//! so no path is walked on the CPU. CPU geometry setup is a constant number of steps per
//! primitive (section 7).

use bgl::{pipeline, DeclaredFixture, Instance};
use libbreenix::gpu::{self, abi};

use crate::color::Color;
use crate::device::{self, Table};
use crate::surface::{word, Box64, Rect, Surface};
use crate::work;

/// One instance of a shape pipeline over `visible`, with parameters `params`.
fn shape(fb: &mut Surface, pipe: u32, colour: u32, visible: Box64, params: &[i32]) {
    let mut p = [0u32; 16];
    for (slot, v) in p.iter_mut().zip(params) {
        *slot = *v as u32;
    }
    fb.submit(|c| c.draw(pipe, colour, 0, 0, 0, &[Instance { rect: visible.corners(), params: p }]));
}

/// The pixels of the half-open rectangle `(x, y, w, h)` (section 5.1): one `solid` instance.
pub fn fill_rect(fb: &mut Surface, x: i32, y: i32, w: i32, h: i32, color: Color) {
    let r = Box64::of(x, y, w, h).intersect(&fb.clip_box());
    if r.is_empty() {
        return;
    }
    work::add(1);
    fb.submit(|c| c.solid(word(color), &[r.corners()]));
    fb.mark(r);
}

/// The one-pixel perimeter of `(x, y, w, h)` (section 5.2): its visible edges as `solid`
/// rectangles in one draw. Marks the whole rectangle.
pub fn draw_rect(fb: &mut Surface, x: i32, y: i32, w: i32, h: i32, color: Color) {
    if w <= 0 || h <= 0 {
        return;
    }
    let r = Box64::of(x, y, w, h);
    let clip = fb.clip_box();
    if r.intersect(&clip).is_empty() {
        return;
    }
    let edges = [
        Box64 { x0: r.x0, y0: r.y0, x1: r.x1, y1: r.y0 + 1 },
        Box64 { x0: r.x0, y0: r.y1 - 1, x1: r.x1, y1: r.y1 },
        Box64 { x0: r.x0, y0: r.y0 + 1, x1: r.x0 + 1, y1: r.y1 - 1 },
        Box64 { x0: r.x1 - 1, y0: r.y0 + 1, x1: r.x1, y1: r.y1 - 1 },
    ];
    work::add(edges.len() as u64);
    let mut visible = [[0i32; 4]; 4];
    let mut n = 0;
    for e in edges {
        let b = e.intersect(&clip);
        if !b.is_empty() {
            visible[n] = b.corners();
            n += 1;
        }
    }
    if n > 0 {
        fb.submit(|c| c.solid(word(color), &visible[..n]));
    }
    fb.mark(r);
}

/// The pixels of section 5.3's integer walk from `(x0, y0)` to `(x1, y1)`, both endpoints
/// included, over the visible part of its bounding box: one `line` instance.
pub fn draw_line(fb: &mut Surface, x0: i32, y0: i32, x1: i32, y1: i32, color: Color) {
    let (ax, ay, bx, by) = (x0 as i64, y0 as i64, x1 as i64, y1 as i64);
    let bbox = Box64 { x0: ax.min(bx), y0: ay.min(by), x1: ax.max(bx) + 1, y1: ay.max(by) + 1 };
    let visible = bbox.intersect(&fb.clip_box());
    if visible.is_empty() {
        return;
    }
    work::add(1);
    shape(fb, pipeline::LINE, word(color), visible, &[x0, y0, x1, y1]);
    fb.mark(bbox);
}

/// The circle's bounding box `(cx − r, cy − r, 2r + 1, 2r + 1)` in i64; empty when `r < 0`.
fn circle_box(cx: i32, cy: i32, r: i32) -> Box64 {
    if r < 0 {
        return Box64::EMPTY;
    }
    let (cx, cy, r) = (cx as i64, cy as i64, r as i64);
    Box64 { x0: cx - r, y0: cy - r, x1: cx + r + 1, y1: cy + r + 1 }
}

/// The pixels with `(x − cx)² + (y − cy)² ≤ r²` (section 5.4): one `circle_fill` instance.
pub fn fill_circle(fb: &mut Surface, cx: i32, cy: i32, r: i32, color: Color) {
    let bbox = circle_box(cx, cy, r);
    let visible = bbox.intersect(&fb.clip_box());
    if visible.is_empty() {
        return;
    }
    work::add(1);
    shape(fb, pipeline::CIRCLE_FILL, word(color), visible, &[cx, cy, r]);
    fb.mark(bbox);
}

/// The midpoint circle of section 5.5: one `circle_outline` instance.
pub fn draw_circle(fb: &mut Surface, cx: i32, cy: i32, r: i32, color: Color) {
    let bbox = circle_box(cx, cy, r);
    let visible = bbox.intersect(&fb.clip_box());
    if visible.is_empty() {
        return;
    }
    work::add(1);
    shape(fb, pipeline::CIRCLE_OUTLINE, word(color), visible, &[cx, cy, r]);
    fb.mark(bbox);
}

/// `(x, y, w, h)` with section 5.6's rounded corners: one `rounded_rect` instance; the
/// device applies `r = min(radius, w / 2, h / 2)` and treats `r ≤ 0` as a plain rectangle.
pub fn rounded_rect(fb: &mut Surface, x: i32, y: i32, w: i32, h: i32, radius: i32, color: Color) {
    if w <= 0 || h <= 0 {
        return;
    }
    let rect = Box64::of(x, y, w, h);
    let visible = rect.intersect(&fb.clip_box());
    if visible.is_empty() {
        return;
    }
    work::add(1);
    shape(fb, pipeline::ROUNDED_RECT, word(color), visible, &[x, y, w, h, radius]);
    fb.mark(rect);
}

/// Section 5.7's vertical gradient from `top` to `bottom` over `(x, y, w, h)`: one
/// `gradient_v` instance over the visible columns.
pub fn gradient_v(fb: &mut Surface, x: i32, y: i32, w: i32, h: i32, top: Color, bottom: Color) {
    if w <= 0 || h <= 0 {
        return;
    }
    let rect = Box64::of(x, y, w, h);
    let visible = rect.intersect(&fb.clip_box());
    if visible.is_empty() {
        return;
    }
    work::add(1);
    shape(fb, pipeline::GRADIENT_V, word(top), visible, &[y, h, word(bottom) as i32]);
    fb.mark(rect);
}
/// The shade table: `SHADE_LEVELS` square tiles of side `SHADE_TILE` side by side, tile `k`
/// covering `SHADE_STEP * (k + 1)` of 255 throughout. Its device table slot is 3.
const SHADE_TILE: usize = 64;
const SHADE_LEVELS: usize = 16;
const SHADE_STEP: usize = 12;
const SHADE_WIDTH: usize = SHADE_LEVELS * SHADE_TILE;
static SHADE: [u8; SHADE_WIDTH * SHADE_TILE] = shade_table();

const fn shade_table() -> [u8; SHADE_WIDTH * SHADE_TILE] {
    let mut table = [0u8; SHADE_WIDTH * SHADE_TILE];
    let mut i = 0;
    while i < table.len() {
        table[i] = (SHADE_STEP * (i % SHADE_WIDTH / SHADE_TILE + 1)) as u8;
        i += 1;
    }
    table
}

/// The shade table's texture in the process's context, uploaded whole the first time.
fn shade_texture() -> Result<Table, i64> {
    device::aside(|d| {
        d.table(3, |context| {
            let (w, h) = (SHADE_WIDTH as u32, SHADE_TILE as u32);
            let texture = gpu::texture_create(abi::format::R8, w, h)?;
            match bgl::fixture_upload(DeclaredFixture::table(&SHADE), context, texture, [0, 0, w, h], w, abi::upload_source::R8) {
                Ok(()) => Ok(Table { texture, cell_w: h, cell_h: h, uploaded: w as u64 * h as u64 }),
                Err(e) => {
                    gpu::resource_destroy(texture);
                    Err(e)
                }
            }
        })
    })
}

/// The shade table's tile that draws `alpha` of 255: the nearest of its levels (12, 24, ..., 192),
/// or no tile for an alpha nearer 0 than 12.
pub fn shade_level(alpha: u8) -> Option<usize> {
    let level = (alpha as usize + SHADE_STEP / 2) / SHADE_STEP;
    (level > 0).then(|| level.min(SHADE_LEVELS) - 1)
}

/// The coverage `shade` draws `alpha` with: its level's, out of 255.
pub fn shade_alpha(alpha: u8) -> u8 {
    shade_level(alpha).map_or(0, |k| (SHADE_STEP * (k + 1)) as u8)
}

/// `color` laid over the pixels of `(x, y, w, h)` at `shade_alpha(alpha)` of 255: a translucent
/// fill, such as the dimming behind a dialog. One `coverage` instance per tile of the visible
/// part, sampling the shade table (uploaded once per context), submitted in bands under half
/// the work cap as a large glyph is.
pub fn shade(fb: &mut Surface, x: i32, y: i32, w: i32, h: i32, color: Color, alpha: u8) {
    if w > 0 && h > 0 {
        shade_boxes(fb, Box64::of(x, y, w, h), &[Box64::of(x, y, w, h)], color, alpha);
    }
}

/// The largest `s` with `s × s ≤ n`.
fn isqrt(n: i64) -> i64 {
    let mut s = 0i64;
    let mut bit = 1i64 << 30;
    while bit > 0 {
        if (s + bit) * (s + bit) <= n {
            s += bit;
        }
        bit >>= 1;
    }
    s
}

/// The rows of `(x, y, w, h)` with corners of radius `r` (at most half of either side), as
/// boxes: one for the straight middle and one per run of corner rows of equal inset. A row's
/// inset is where the corner's circle crosses the row's centre line, to the nearest pixel.
pub fn rounded_rows(x: i32, y: i32, w: i32, h: i32, r: i32) -> alloc::vec::Vec<[i32; 4]> {
    let r = r.min(w / 2).min(h / 2).max(0);
    let mut rows: alloc::vec::Vec<[i32; 4]> = alloc::vec::Vec::new();
    let inset = |i: i32| {
        // In half pixels: the centre line is 2r − 2i − 1 from the circle's centre.
        let (r2, d) = (2 * r as i64, (2 * r - 2 * i - 1) as i64);
        (r as i64 - (isqrt(r2 * r2 - d * d) + 1) / 2) as i32
    };
    let push = |rows: &mut alloc::vec::Vec<[i32; 4]>, top: i32, inset: i32| match rows.last_mut() {
        Some(last) if last[3] == top && last[0] == x + inset => last[3] = top + 1,
        _ => rows.push([x + inset, top, x + w - inset, top + 1]),
    };
    for i in 0..r {
        push(&mut rows, y + i, inset(i));
    }
    if h > 2 * r {
        rows.push([x, y + r, x + w, y + h - r]);
    }
    for i in (0..r).rev() {
        push(&mut rows, y + h - 1 - i, inset(i));
    }
    rows
}

/// The parts of `b` outside `hole`: at most four boxes.
fn minus(b: Box64, hole: Box64) -> impl Iterator<Item = Box64> {
    let cut = b.intersect(&hole);
    let parts = if cut.is_empty() {
        [b, Box64::EMPTY, Box64::EMPTY, Box64::EMPTY]
    } else {
        [
            Box64 { y1: cut.y0, ..b },
            Box64 { y0: cut.y1, ..b },
            Box64 { y0: cut.y0, y1: cut.y1, x1: cut.x0, ..b },
            Box64 { y0: cut.y0, y1: cut.y1, x0: cut.x1, ..b },
        ]
    };
    parts.into_iter().filter(|p| !p.is_empty())
}

/// `shade` over `(x, y, w, h)` with corners of radius `r`, leaving out `hole` (`x, y, w, h`;
/// a zero-sized hole shades the whole shape), such as the middle of a shadow that an opaque panel covers: its rows
/// (`rounded_rows`) in one submission.
pub fn shade_rounded(fb: &mut Surface, x: i32, y: i32, w: i32, h: i32, r: i32, hole: [i32; 4], color: Color, alpha: u8) {
    if w <= 0 || h <= 0 {
        return;
    }
    let hole = if hole[2] > 0 && hole[3] > 0 { Box64::of(hole[0], hole[1], hole[2], hole[3]) } else { Box64::EMPTY };
    let boxes: alloc::vec::Vec<Box64> = rounded_rows(x, y, w, h, r).iter()
        .flat_map(|b| minus(Box64 { x0: b[0] as i64, y0: b[1] as i64, x1: b[2] as i64, y1: b[3] as i64 }, hole)).collect();
    shade_boxes(fb, Box64::of(x, y, w, h), &boxes, color, alpha);
}

/// `boxes`, which lie in `whole` and do not overlap, shaded: tiled by the shade table's tiles.
fn shade_boxes(fb: &mut Surface, whole: Box64, boxes: &[Box64], color: Color, alpha: u8) {
    let Some(level) = shade_level(alpha) else { return };
    if whole.intersect(&fb.clip_box()).is_empty() {
        return;
    }
    let table = match shade_texture() {
        Ok(t) => t,
        Err(e) => return fb.fail(e),
    };
    let tile = SHADE_TILE as i64;
    let source = (level * SHADE_TILE) as u32;
    // Coverage costs 256 steps a pixel and its blend one more (ttf_font::draw_atlas).
    let budget = abi::limits::WORK / 2 / 257;
    let mut instances: alloc::vec::Vec<Instance> = alloc::vec::Vec::new();
    let mut area = 0u64;
    let send = |fb: &mut Surface, instances: &mut alloc::vec::Vec<Instance>| {
        if !instances.is_empty() {
            work::add(instances.len() as u64);
            fb.submit(|c| c.draw(pipeline::COVERAGE, word(color), table.texture, 0, 0, instances));
            instances.clear();
        }
    };
    let clip = fb.clip_box();
    for visible in boxes.iter().map(|b| b.intersect(&clip)).filter(|b| !b.is_empty()) {
        let mut y0 = visible.y0;
        while y0 < visible.y1 {
            let y1 = (y0 + tile).min(visible.y1);
            let mut x0 = visible.x0;
            while x0 < visible.x1 {
                let x1 = (x0 + tile).min(visible.x1);
                let cell = ((x1 - x0) * (y1 - y0)) as u64;
                if area + cell > budget {
                    send(fb, &mut instances);
                    area = 0;
                }
                let mut params = [0u32; 16];
                params[0] = x0 as i32 as u32;
                params[1] = y0 as i32 as u32;
                params[2] = source;
                instances.push(Instance { rect: [x0 as i32, y0 as i32, x1 as i32, y1 as i32], params });
                area += cell;
                x0 = x1;
            }
            y0 = y1;
        }
    }
    send(fb, &mut instances);
    fb.mark(whole);
}

/// The pixels of all of `rects`, one `solid` instance for each that is visible: a picture of few
/// colors is a few draws, however many rectangles it has.
pub fn fill_rects(fb: &mut Surface, rects: &[Rect], color: Color) {
    solid_rects(fb, rects, word(color));
}

/// Make the pixels of all of `rects` transparent, on a surface with premultiplied alpha.
pub fn clear_rects(fb: &mut Surface, rects: &[Rect]) {
    solid_rects(fb, rects, 0);
}

fn solid_rects(fb: &mut Surface, rects: &[Rect], word: u32) {
    let clip = fb.clip_box();
    for rects in rects.chunks(1 << 14) {
        let mut whole = Box64::EMPTY;
        let visible: alloc::vec::Vec<[i32; 4]> = rects.iter().map(|r| Box64::of(r.x, r.y, r.w, r.h).intersect(&clip)).filter(|r| !r.is_empty())
            .inspect(|r| whole = if whole.is_empty() { *r } else { whole.union(r) })
            .map(|r| r.corners()).collect();
        if visible.is_empty() {
            continue;
        }
        work::add(visible.len() as u64);
        fb.submit(|c| c.solid(word, &visible));
        fb.mark(whole);
    }
}
