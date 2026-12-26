//! Pure RGB canvas. Coordinates outside the canvas are clipped.
//!
//! What moves lies in a second layer beside the pixels, which a canvas has only while something on
//! it does: the number of each pixel's material (`materials`), or 0. The pixel's color is then the
//! one that the material was painted with.
extern crate alloc;
use self::alloc::{sync::Arc, vec, vec::Vec};
use core::cell::OnceCell;

#[path = "textures.rs"] pub mod textures;
#[path = "materials.rs"] pub mod materials;
use textures::Paint;

pub type Color = [u8; 3];
pub type Point = (i32, i32);

/// Brush and eraser disc radii in pixels.
#[derive(Clone, Copy)]
pub enum Radius {
    Small,
    Medium,
    Large,
}
impl Radius {
    pub fn pixels(self) -> i64 {
        match self {
            Self::Small => 2,
            Self::Medium => 5,
            Self::Large => 10,
        }
    }
}

/// The materials of a canvas, one number for each pixel, and how many of them are not 0: never none.
#[derive(Clone)]
struct Layer { cells: Arc<Vec<u8>>, count: usize }

/// Some neighbouring pixels in a row that have one color and one material.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run { pub x: usize, pub y: usize, pub width: usize, pub color: Color, pub material: u8 }

#[derive(Clone)]
pub struct Canvas {
    width: usize,
    height: usize,
    /// Where its first pixel lies on the drawing it is a part of, which the textures are fixed to.
    origin: Point,
    pixels: Arc<Vec<u8>>,
    layer: Option<Layer>,
    digest: OnceCell<[u8; 32]>,
}
impl Canvas {
    /// A white, row-major RGB canvas.
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            origin: (0, 0),
            layer: None,
            pixels: Arc::new(vec![
                255;
                width
                    .checked_mul(height)
                    .and_then(|n| n.checked_mul(3))
                    .expect("canvas size overflow")
            ]),
            digest: OnceCell::new(),
        }
    }
    /// Extend the image with white pixels, preserving the original coordinates.
    pub(crate) fn grow(&mut self, width: usize, height: usize) {
        let width = width.max(self.width);
        let height = height.max(self.height);
        if width == self.width && height == self.height { return; }
        let mut grown = Self::new(width, height);
        for y in 0..self.height {
            let old = y * self.width * 3;
            let new = y * width * 3;
            grown.pixels_mut()[new..new + self.width * 3].copy_from_slice(&self.pixels[old..old + self.width * 3]);
        }
        if let Some(layer) = &self.layer {
            let mut cells = vec![0; width * height];
            for (new, old) in cells.chunks_exact_mut(width).zip(layer.cells.chunks_exact(self.width)) { new[..self.width].copy_from_slice(old); }
            grown.layer = Some(Layer { cells: Arc::new(cells), count: layer.count });
        }
        *self = grown;
    }
    pub fn dimensions(&self) -> (usize, usize) { (self.width, self.height) }
    pub(crate) fn pixels_mut(&mut self) -> &mut [u8] {
        self.digest.take();
        Arc::make_mut(&mut self.pixels).as_mut_slice()
    }
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
    /// The number of each pixel's material, while anything on the canvas moves.
    pub fn materials(&self) -> Option<&[u8]> { self.layer.as_ref().map(|layer| layer.cells.as_slice()) }
    /// Whether there is a material of that number.
    pub fn knows(material: u8) -> bool { materials::of(material).is_some() }
    /// Give every pixel its material, 0 for none. Returns whether there is one known number for
    /// each of them; if not, nothing changes.
    pub(crate) fn set_materials(&mut self, cells: Vec<u8>) -> bool {
        if cells.len() != self.width * self.height || cells.iter().any(|&m| m != 0 && !Self::knows(m)) { return false; }
        self.digest.take();
        let count = cells.iter().filter(|&&m| m != 0).count();
        self.layer = (count > 0).then(|| Layer { cells: Arc::new(cells), count });
        true
    }
    /// The picture's RGB bytes, with what moves as it looks at the start of its loop.
    pub fn still(&self) -> Vec<u8> {
        let mut rgb = self.pixels.to_vec();
        let mut tiles: [Option<Vec<u8>>; materials::MATERIALS.len()] = [const { None }; materials::MATERIALS.len()];
        self.living_runs(|run| {
            let Some(material) = materials::of(run.material) else { return };
            let (tile, side) = (tiles[usize::from(run.material) - 1].get_or_insert_with(|| material.tile()(0)), material.side as usize);
            for x in run.x..run.x + run.width {
                let i = (run.y * self.width + x) * 3;
                rgb[i..i + 3].copy_from_slice(&material.shade(tile[run.y % side * side + x % side], run.color));
            }
        });
        rgb
    }
    /// The whole canvas in one piece, for somebody who joins: the pixels, and the materials after
    /// them if anything moves.
    pub fn to_bytes(&self) -> Vec<u8> { [self.pixels.as_slice(), self.materials().unwrap_or(&[])].concat() }
    /// The canvas of that size that `to_bytes` gave; `None` for bytes that are none.
    pub fn from_bytes(width: usize, height: usize, bytes: &[u8]) -> Option<Self> {
        let (pixels, materials) = bytes.split_at_checked(width * height * 3)?;
        let mut canvas = Self::new(width, height);
        canvas.pixels_mut().copy_from_slice(pixels);
        (materials.is_empty() || canvas.set_materials(materials.to_vec())).then_some(canvas)
    }
    /// White everywhere.
    pub fn clear(&mut self) {
        self.pixels_mut().fill(255);
        self.layer = None;
    }
    /// Whether it is bare paper. What moves is none, though it may have been painted in white.
    pub fn is_blank(&self) -> bool { self.layer.is_none() && self.pixels.iter().all(|&b| b == 255) }
    /// Whether the other, of the same size, shows the same in the columns `x` and the rows `y`.
    pub fn same_within(&self, other: &Self, x: core::ops::Range<usize>, y: core::ops::Range<usize>) -> bool {
        let (materials, others) = (self.materials(), other.materials());
        self.dimensions() == other.dimensions() && y.into_iter().all(|y| {
            let cells = y * self.width + x.start..y * self.width + x.end;
            let colors = cells.start * 3..cells.end * 3;
            self.pixels[colors.clone()] == other.pixels[colors] && materials.map(|m| &m[cells.clone()]) == others.map(|m| &m[cells.clone()])
        })
    }
    /// Whether the other shows the same picture, movement included.
    pub fn same(&self, other: &Self) -> bool { self.pixels == other.pixels && self.materials() == other.materials() }
    /// Whether the other is this very image, by where the two are kept.
    pub fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pixels, &other.pixels) && self.materials().map(<[u8]>::as_ptr) == other.materials().map(<[u8]>::as_ptr)
    }
    fn color(&self, x: usize, y: usize) -> Color {
        let i = (y * self.width + x) * 3;
        [self.pixels[i], self.pixels[i + 1], self.pixels[i + 2]]
    }
    /// What it takes of the history's room.
    fn bytes(&self) -> usize { self.pixels.len() + self.layer.as_ref().map_or(0, |layer| layer.cells.len()) }

    /// Give the runs of the pixels that differ from those of `previous`, an image of the same size,
    /// or of all of them. Returns whether there were any.
    pub fn each_run(&self, previous: Option<&Self>, mut emit: impl FnMut(Run)) -> bool {
        let previous = previous.filter(|p| (p.width, p.height) == (self.width, self.height));
        let layer = self.materials();
        let old_layer = previous.and_then(|p| p.materials());
        if previous.is_some_and(|p| self.is(p)) { return false; }
        let mut any = false;
        for y in 0..self.height {
            let (cells, colors) = (y * self.width..(y + 1) * self.width, y * self.width * 3..(y + 1) * self.width * 3);
            let (row, materials) = (&self.pixels[colors.clone()], layer.map(|l| &l[cells.clone()]));
            let old = previous.map(|p| (&p.pixels[colors.clone()], old_layer.map(|l| &l[cells.clone()])));
            if old == Some((row, materials)) { continue; }
            let material = |x: usize| materials.map_or(0, |m| m[x]);
            let changed = |x: usize| old.is_none_or(|(old, m)| row[x * 3..x * 3 + 3] != old[x * 3..x * 3 + 3] || material(x) != m.map_or(0, |m| m[x]));
            let mut x = 0;
            while x < self.width {
                if !changed(x) { x += 1; continue; }
                let (start, color, kind) = (x, [row[x * 3], row[x * 3 + 1], row[x * 3 + 2]], material(x));
                x += 1;
                while x < self.width && row[x * 3..x * 3 + 3] == color && material(x) == kind && changed(x) { x += 1; }
                emit(Run { x: start, y, width: x - start, color, material: kind });
                any = true;
            }
        }
        any
    }
    /// Emit only pixels that differ from the image already on a retained target.
    pub fn render_changes(&self, previous: &Self, mut emit: impl FnMut(usize, usize, usize, Color)) -> bool {
        self.each_run(Some(previous), |run| emit(run.x, run.y, run.width, run.color))
    }
    /// The runs of what moves, unless nothing does.
    pub fn living_runs(&self, mut emit: impl FnMut(Run)) {
        let Some(cells) = self.materials() else { return };
        for (y, row) in cells.chunks_exact(self.width).enumerate() {
            let mut x = 0;
            while let Some(skip) = row[x..].iter().position(|&m| m != 0) {
                let start = x + skip;
                let (color, material) = (self.color(start, y), row[start]);
                x = start + 1;
                while x < self.width && row[x] == material && self.color(x, y) == color { x += 1; }
                emit(Run { x: start, y, width: x - start, color, material });
            }
        }
    }
    /// Copy a bounded patch for a temporary stroke preview, preserving RGB bytes.
    pub fn region(&self, x: usize, y: usize, width: usize, height: usize) -> Self {
        assert!(x <= self.width && width <= self.width - x);
        assert!(y <= self.height && height <= self.height - y);
        let mut patch = Self::new(width, height);
        for row in 0..height {
            let start = ((y + row) * self.width + x) * 3;
            patch.pixels_mut()[row * width * 3..(row + 1) * width * 3]
                .copy_from_slice(&self.pixels[start..start + width * 3]);
        }
        patch.origin = (self.origin.0 + x as i32, self.origin.1 + y as i32);
        if let Some(cells) = self.materials() {
            let mut part = Vec::with_capacity(width * height);
            for row in y..y + height { part.extend_from_slice(&cells[row * self.width + x..][..width]); }
            patch.set_materials(part);
        }
        patch
    }
    pub fn preview(&self, points: &[Point], draw: impl FnOnce(&mut Self, &[Point])) -> Self {
        let mut image = self.clone();
        draw(&mut image, points);
        image
    }
    pub fn digest(&self) -> [u8; 32] {
        *self.digest.get_or_init(|| match self.materials() {
            None => libpixcheck::sha256(&self.pixels),
            Some(cells) => libpixcheck::sha256(&[self.pixels.as_slice(), cells].concat()),
        })
    }
    fn put(&mut self, x: i64, y: i64, color: Color) {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            let i = (y as usize * self.width + x as usize) * 3;
            if self.pixels[i..i + 3] != color { self.pixels_mut()[i..i + 3].copy_from_slice(&color); }
            if self.layer.is_some() { self.set_material(i / 3, 0); }
        }
    }
    /// Put a pixel of `paint` there, on the canvas, in the color that the paint has at that place.
    fn put_paint(&mut self, x: i64, y: i64, color: Color, material: u8) {
        self.put(x, y, color);
        if material != 0 && x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            self.set_material(y as usize * self.width + x as usize, material);
        }
    }
    fn set_material(&mut self, i: usize, material: u8) {
        let size = self.width * self.height;
        if self.layer.is_none() && material == 0 { return; }
        let layer = self.layer.get_or_insert_with(|| Layer { cells: Arc::new(vec![0; size]), count: 0 });
        let old = layer.cells[i];
        if old != material {
            self.digest.take();
            Arc::make_mut(&mut layer.cells)[i] = material;
            layer.count = layer.count + usize::from(material != 0) - usize::from(old != 0);
        }
        if layer.count == 0 { self.layer = None; }
    }
    fn trace(&mut self, a: Point, b: Point, mut stamp: impl FnMut(&mut Self, i64, i64)) {
        let (mut x, mut y) = (a.0 as i64, a.1 as i64);
        let (x1, y1) = (b.0 as i64, b.1 as i64);
        let dx = (x1 - x).abs();
        let dy = -(y1 - y).abs();
        let sx = if x < x1 { 1 } else { -1 };
        let sy = if y < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            stamp(self, x, y);
            if x == x1 && y == y1 {
                break;
            }
            let e = 2 * err;
            if e >= dy {
                err += dy;
                x += sx;
            }
            if e <= dx {
                err += dx;
                y += sy;
            }
        }
    }
    fn stroke(&mut self, points: &[Point], radius: i64, color: Color) {
        let stamp = |c: &mut Self, x: i64, y: i64| {
            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    if dx * dx + dy * dy <= radius * radius {
                        c.put(x + dx, y + dy, color);
                    }
                }
            }
        };
        if let Some(&first) = points.first() {
            self.trace(first, first, stamp);
            for pair in points.windows(2) {
                self.trace(pair[0], pair[1], stamp);
            }
        }
    }
    /// Pencil: one-pixel Bresenham polyline through the delivered points.
    pub fn pencil(&mut self, points: &[Point], color: Color) {
        self.stroke(points, 0, color);
    }
    /// Brush: stamp the selected disc along the Bresenham polyline.
    pub fn brush(&mut self, points: &[Point], radius: Radius, color: Color) {
        self.stroke(points, radius.pixels(), color);
    }
    /// Eraser: stamp the selected disc in the white background colour.
    pub fn erase(&mut self, points: &[Point], radius: Radius) {
        self.stroke(points, radius.pixels(), [255; 3]);
    }
    /// Line: one-pixel Bresenham segment from press to release.
    pub fn line(&mut self, press: Point, release: Point, color: Color) {
        self.trace(press, release, |c, x, y| c.put(x, y, color));
    }
    /// Rectangle: one-pixel outline with press and release as opposite corners.
    pub fn rectangle(&mut self, a: Point, b: Point, color: Color) {
        self.line(a, (b.0, a.1), color);
        self.line((b.0, a.1), b, color);
        self.line(b, (a.0, b.1), color);
        self.line((a.0, b.1), a, color);
    }
    /// Circle: midpoint outline centred at the press, with floor Euclidean radius.
    pub fn circle(&mut self, press: Point, release: Point, color: Color) {
        let r = distance(press, release);
        let (mut x, mut y, mut err) = (r, 0i64, 1 - r);
        while x >= y {
            for (ox, oy) in [
                (x, y),
                (y, x),
                (-y, x),
                (-x, y),
                (-x, -y),
                (-y, -x),
                (y, -x),
                (x, -y),
            ] {
                self.put(press.0 as i64 + ox, press.1 as i64 + oy, color);
            }
            y += 1;
            if err < 0 {
                err += 2 * y + 1;
            } else {
                x -= 1;
                err += 2 * (y - x) + 1;
            }
        }
    }
    /// Fill: replace the pressed pixel's four-connected colour region.
    pub fn fill(&mut self, point: Point, color: Color) { self.fill_with(point, Paint::plain(color)); }
    /// The region of one paint round the pressed pixel: a wall of bricks is one region, whichever of
    /// its shades was pressed, and what moves is not one with a plain area of its color.
    fn fill_with(&mut self, (x, y): Point, paint: Paint) {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        let cell = |c: &Self, i: usize| c.materials().map_or(0, |cells| cells[i]);
        let kind = cell(self, y * self.width + x);
        let place = |(x, y): (usize, usize), origin: Point| (x as i32 + origin.0, y as i32 + origin.1);
        let origin = self.origin;
        let now = if kind == 0 {
            // The guess looks at places on the drawing, as the textures do.
            let (ox, oy) = (origin.0 as usize, origin.1 as usize);
            textures::guess((ox..ox + self.width, oy..oy + self.height), |x, y| self.color(x - ox, y - oy), (x + ox, y + oy))
        } else {
            Paint::plain(self.color(x, y))
        };
        let material = paint.material();
        if kind == material && (paint == now || material != 0 && materials::base(material, paint.color) == now.color) { return; }
        let mut seen = vec![false; self.width * self.height];
        let mut filled = vec![false; self.width * self.height];
        seen[y * self.width + x] = true;
        let (mut stack, mut specks) = (vec![(x, y)], Vec::new());
        while let Some((x, y)) = stack.pop() {
            let i = y * self.width + x;
            let at = place((x, y), origin);
            // The paper that shows through crayon is no edge: what lies past a speck of it counts.
            if cell(self, i) == kind && self.color(x, y) == now.fill(at.0, at.1) {
                filled[i] = true;
                self.put_paint(x as i64, y as i64, paint.fill(at.0, at.1), material);
            } else {
                specks.push((x, y));
            }
            for (nx, ny) in [
                (x.wrapping_sub(1), y),
                (x + 1, y),
                (x, y.wrapping_sub(1)),
                (x, y + 1),
            ] {
                if nx < self.width && ny < self.height && !core::mem::replace(&mut seen[ny * self.width + nx], true) {
                    let at = place((nx, ny), origin);
                    if now.leaves(at.0, at.1) || cell(self, ny * self.width + nx) == kind && self.color(nx, ny) == now.fill(at.0, at.1) { stack.push((nx, ny)); }
                }
            }
        }
        // A speck goes with the crayon all round it.
        for (x, y) in specks {
            let inside = |x: usize, y: usize| x >= self.width || y >= self.height || filled[y * self.width + x];
            if inside(x.wrapping_sub(1), y) && inside(x + 1, y) && inside(x, y.wrapping_sub(1)) && inside(x, y + 1) {
                let at = place((x, y), origin);
                self.put_paint(x as i64, y as i64, paint.fill(at.0, at.1), material);
            }
        }
    }
    /// Draw with a texture. The brush stamps its disc, and so do the pencil, whose one pixel would
    /// show nothing of a texture, with the smallest disc, and the line, along its length. The
    /// rectangle and the circle are painted whole, and the fill fills.
    pub fn textured(&mut self, tool: u8, points: &[Point], radius: i32, paint: Paint) {
        let (Some(&first), Some(&last)) = (points.first(), points.last()) else { return };
        match tool {
            0 => self.stamp(points, Radius::Small.pixels() as i32, paint),
            1 => self.stamp(points, radius, paint),
            2 => self.stamp(&[first, last], radius, paint),
            3 | 4 => for (y, x) in area(tool, first, last, (self.width, self.height)) {
                for x in x { self.put_fill(x, y, paint); }
            },
            _ => self.fill_with(first, paint),
        }
    }
    fn put_fill(&mut self, x: i32, y: i32, paint: Paint) {
        self.put_paint(x.into(), y.into(), paint.fill(x + self.origin.0, y + self.origin.1), paint.material());
    }
    /// Paint letters: `runs` say how much of each pixel, of 15, they cover, row by row of an area
    /// `width` wide that starts at `(x, y)`. The edge of what moves is a pixel's edge.
    pub fn letters(&mut self, (x, y): Point, width: usize, runs: impl Iterator<Item = (u8, usize)>, paint: Paint) {
        let mut next = 0;
        for (level, count) in runs {
            let run = next..next + count;
            next = run.end;
            if level == 0 { continue; }
            for i in run {
                let (px, py) = (x + (i % width) as i32, y + (i / width) as i32);
                if px < 0 || py < 0 || px as usize >= self.width || py as usize >= self.height { continue; }
                let at = py as usize * self.width + px as usize;
                if level == 15 { self.put_fill(px, py, paint); continue; }
                if paint.material() != 0 || self.materials().is_some_and(|m| m[at] != 0) {
                    if level >= 8 { self.put_fill(px, py, paint); }
                    continue;
                }
                let (over, under) = (paint.fill(px + self.origin.0, py + self.origin.1), self.color(px as usize, py as usize));
                let part = u16::from(level);
                self.put(px.into(), py.into(), core::array::from_fn(|c| ((u16::from(over[c]) * part + u16::from(under[c]) * (15 - part) + 7) / 15) as u8));
            }
        }
    }
    /// Stamp a disc of the paint along the path.
    fn stamp(&mut self, points: &[Point], radius: i32, paint: Paint) {
        let reach = paint.reach(radius);
        let material = paint.material();
        let mut last: Option<(i64, i64)> = None;
        let mut stamp = |c: &mut Self, x: i64, y: i64| {
            for dy in -reach..=reach {
                for dx in -reach..=reach {
                    let far = dx * dx + dy * dy;
                    if far > reach * reach { continue; }
                    let (px, py) = (x + i64::from(dx), y + i64::from(dy));
                    // The stamp before this one has painted what it was at least as near to, and all
                    // that it covered of a paint that is as thick at its edge.
                    if let Some((lx, ly)) = last {
                        let before = (px - lx).pow(2) + (py - ly).pow(2);
                        if before <= i64::from(if reach == radius { reach * reach } else { far }) { continue; }
                    }
                    if px < 0 || py < 0 || px >= c.width as i64 || py >= c.height as i64 { continue; }
                    let at = (px as i32 + c.origin.0, py as i32 + c.origin.1);
                    if let Some(color) = paint.stroke(at.0, at.1, far, radius) { c.put_paint(px, py, color, material); }
                }
            }
            last = Some((x, y));
        };
        let Some(&first) = points.first() else { return };
        self.trace(first, first, &mut stamp);
        for pair in points.windows(2) { self.trace(pair[0], pair[1], &mut stamp); }
    }
}

/// The rows of the area that a textured rectangle (tool 3) or circle (4) between two points paints
/// on an image of that size: each row, and its columns.
pub fn area(tool: u8, a: Point, b: Point, (width, height): (usize, usize)) -> Vec<(i32, core::ops::Range<i32>)> {
    let within = |from: i64, to: i64, end: usize| from.max(0) as i32..(to + 1).clamp(0, end as i64) as i32;
    let (ax, ay, bx, by): (i64, i64, i64, i64) = (a.0.into(), a.1.into(), b.0.into(), b.1.into());
    let r = distance(a, b);
    let (rows, circle) = if tool == 4 { (within(ay - r, ay + r, height), true) } else { (within(ay.min(by), ay.max(by), height), false) };
    rows.map(|y| {
        // The disc's edge is the outline that a plain circle draws.
        let half = if circle { floor_sqrt((r * r + r - (i64::from(y) - ay).pow(2)) as u128) } else { 0 };
        (y, if circle { within(ax - half, ax + half, width) } else { within(ax.min(bx), ax.max(bx), width) })
    }).filter(|(_, x)| !x.is_empty()).collect()
}
/// The whole part of the distance between two points.
fn distance(a: Point, b: Point) -> i64 {
    let (dx, dy) = (b.0 as i64 - a.0 as i64, b.1 as i64 - a.1 as i64);
    floor_sqrt((dx as i128 * dx as i128 + dy as i128 * dy as i128) as u128)
}
fn floor_sqrt(n: u128) -> i64 {
    let (mut lo, mut hi) = (0u128, 1u128 << 33);
    while lo + 1 < hi {
        let m = (lo + hi) / 2;
        if m * m <= n {
            lo = m;
        } else {
            hi = m;
        }
    }
    lo as i64
}

/// Completed canvas states. Push once when an operation is complete, including
/// a stroke or shape on release, a fill, New, or a successfully opened image.
pub struct History {
    base: Canvas,
    past: Vec<Canvas>,
    future: Vec<Canvas>,
}
impl History {
    const BYTE_BUDGET: usize = 32 * 1024 * 1024;
    fn drop_oldest(&mut self) {
        if !self.past.is_empty() { self.base = self.past.remove(0); }
        else { self.future.remove(0); }
    }
    fn states(&self) -> usize { 1 + self.past.len() + self.future.len() }
    pub fn new(base: Canvas) -> Self {
        Self { base, past: Vec::new(), future: Vec::new() }
    }
    pub fn grow(&mut self, width: usize, height: usize) {
        let (w,h) = self.canvas().dimensions();
        let each = if core::iter::once(&self.base).chain(&self.past).chain(&self.future).any(|c| c.layer.is_some()) { 4 } else { 3 };
        let bytes = width.max(w).saturating_mul(height.max(h)).saturating_mul(each);
        // Retain the current drawing even when it alone exceeds the budget.
        // Discard old snapshots before allocating padded replacements.
        while self.states() > 1 && bytes.saturating_mul(self.states()) > Self::BYTE_BUDGET { self.drop_oldest(); }
        self.base.grow(width, height);
        for canvas in self.past.iter_mut().chain(self.future.iter_mut()) { canvas.grow(width, height); }
    }
    pub fn clean_after_grow(&self, width: usize, height: usize, clean: [u8; 32]) -> Option<[u8; 32]> {
        let mut canvas = core::iter::once(&self.base).chain(self.past.iter()).chain(self.future.iter())
            .find(|canvas| canvas.digest() == clean)?.clone();
        canvas.grow(width, height);
        Some(canvas.digest())
    }
    pub fn canvas(&self) -> &Canvas { self.past.last().unwrap_or(&self.base) }
    pub fn undo_depth(&self) -> usize { self.past.len() }
    pub fn redo_depth(&self) -> usize { self.future.len() }
    pub fn push(&mut self, canvas: Canvas) {
        self.future.clear();
        self.past.push(canvas);
        while self.states() > 1 && (self.past.len() > 32 ||
            core::iter::once(&self.base).chain(self.past.iter()).map(Canvas::bytes).sum::<usize>() > Self::BYTE_BUDGET) {
            self.drop_oldest();
        }
    }
    pub fn undo(&mut self) -> bool {
        match self.past.pop() {
            Some(canvas) => { self.future.push(canvas); true }
            None => false,
        }
    }
    pub fn redo(&mut self) -> bool {
        match self.future.pop() {
            Some(canvas) => { self.past.push(canvas); true }
            None => false,
        }
    }
}
