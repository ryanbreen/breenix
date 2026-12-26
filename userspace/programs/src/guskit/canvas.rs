//! Pure RGB canvas. Coordinates outside the canvas are clipped.
//!
//! What moves lies in a second layer beside the pixels, which a canvas has only while something on
//! it does: the number of each pixel's material (`materials`), or 0. The pixel's color is then the
//! one that the material was painted with. A shape that was moved took its paint along, so a pattern
//! starts at an anchor: a pixel shows what the pattern has at its place less the anchor.
extern crate alloc;
use self::alloc::{sync::Arc, vec, vec::Vec};
use core::ops::Range;
use std::sync::OnceLock;

#[path = "textures.rs"] pub mod textures;
#[path = "materials.rs"] pub mod materials;
#[path = "shape.rs"] pub mod shape;
use shape::{Row, Within};
use textures::Paint;

pub type Color = [u8; 3];
pub type Point = (i32, i32);

impl Region {
    /// Its rows on a canvas that wide.
    pub fn runs(&self, width: usize) -> Vec<Row> {
        let mut rows = Vec::new();
        for y in self.rows.clone() { each_stretch(&self.cells[y * width..(y + 1) * width], |x| rows.push((y as i32, x.start as i32..x.end as i32))); }
        rows
    }
}
/// The stretches of a row that are set.
pub fn each_stretch(row: &[bool], mut to: impl FnMut(Range<usize>)) {
    let mut x = 0;
    while let Some(skip) = row[x..].iter().position(|&set| set) {
        let start = x + skip;
        x = start + row[start..].iter().position(|&set| !set).unwrap_or(row.len() - start);
        to(start..x);
    }
}

/// The materials of a canvas, one number for each pixel, and how many of them are not 0: never none.
#[derive(Clone)]
struct Layer { cells: Arc<Vec<u8>>, count: usize, moved: Option<Moved> }
/// For each pixel the number of its material's anchor in the list, or 0 for the canvas's own corner.
#[derive(Clone)]
struct Moved { cells: Arc<Vec<u8>>, anchors: Vec<Point> }
impl Moved {
    fn at(&self, i: usize) -> Point { usize::from(self.cells[i]).checked_sub(1).map_or((0, 0), |n| self.anchors[n]) }
}

/// Some neighboring pixels in a row that have one color, one material, and one anchor of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run { pub x: usize, pub y: usize, pub width: usize, pub color: Color, pub material: u8, pub anchor: Point }

/// The pixels round one that have its paint: for each pixel of the canvas whether it is one, and the smallest
/// rectangle with all of them.
pub struct Region { pub cells: Vec<bool>, pub columns: Range<usize>, pub rows: Range<usize> }

#[derive(Clone)]
pub struct Canvas {
    width: usize,
    height: usize,
    pixels: Arc<Vec<u8>>,
    layer: Option<Layer>,
    digest: OnceLock<[u8; 32]>,
}
impl Canvas {
    /// A white, row-major RGB canvas.
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            layer: None,
            pixels: Arc::new(vec![
                255;
                width
                    .checked_mul(height)
                    .and_then(|n| n.checked_mul(3))
                    .expect("canvas size overflow")
            ]),
            digest: OnceLock::new(),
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
            let moved = layer.moved.as_ref().map(|moved| {
                let mut cells = vec![0; width * height];
                for (new, old) in cells.chunks_exact_mut(width).zip(moved.cells.chunks_exact(self.width)) { new[..self.width].copy_from_slice(old); }
                Moved { cells: Arc::new(cells), anchors: moved.anchors.clone() }
            });
            grown.layer = Some(Layer { cells: Arc::new(cells), count: layer.count, moved });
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
    /// The material and the anchor at the pixel with that number.
    pub fn cell(&self, i: usize) -> (u8, Point) {
        self.layer.as_ref().map_or((0, (0, 0)), |layer| (layer.cells[i], layer.moved.as_ref().map_or((0, 0), |moved| moved.at(i))))
    }
    /// Whether a pattern starts elsewhere than at the canvas's corner.
    pub fn has_anchors(&self) -> bool { self.moved().is_some() }
    fn moved(&self) -> Option<&Moved> { self.layer.as_ref().and_then(|layer| layer.moved.as_ref()) }
    /// Whether the two have the same anchors in some neighboring pixels.
    fn same_anchors(&self, other: &Self, mut cells: Range<usize>) -> bool {
        match (self.moved(), other.moved()) {
            (None, None) => true,
            (Some(a), Some(b)) if Arc::ptr_eq(&a.cells, &b.cells) && a.anchors == b.anchors => true,
            _ => cells.all(|i| self.cell(i).1 == other.cell(i).1),
        }
    }
    /// Whether there is a material of that number.
    pub fn knows(material: u8) -> bool { materials::of(material).is_some() }
    /// Give every pixel its material, 0 for none. Returns whether there is one known number for
    /// each of them; if not, nothing changes.
    pub(crate) fn set_materials(&mut self, cells: Vec<u8>) -> bool {
        if cells.len() != self.width * self.height || cells.iter().any(|&m| m != 0 && !Self::knows(m)) { return false; }
        self.digest.take();
        let count = cells.iter().filter(|&&m| m != 0).count();
        self.layer = (count > 0).then(|| Layer { cells: Arc::new(cells), count, moved: None });
        true
    }
    /// The picture's RGB bytes, with what moves as it looks at the start of its loop.
    pub fn still(&self) -> Vec<u8> {
        let mut rgb = self.pixels.to_vec();
        let mut looks = [const { None }; materials::MATERIALS.len()];
        self.living_runs(|run| {
            let Some(material) = materials::of(run.material) else { return };
            let look = looks[usize::from(run.material) - 1].get_or_insert_with(|| material.moment(0));
            let (right, down) = run.anchor;
            for x in run.x..run.x + run.width {
                let i = (run.y * self.width + x) * 3;
                rgb[i..i + 3].copy_from_slice(&material.shade(look(x as i32 - right, run.y as i32 - down), run.color));
            }
        });
        rgb
    }
    /// The canvas of that size with those RGB pixels; `None` for another number of them.
    pub fn from_pixels(width: usize, height: usize, pixels: &[u8]) -> Option<Self> {
        let mut canvas = Self::new(width, height);
        if pixels.len() != canvas.pixels.len() { return None; }
        canvas.pixels_mut().copy_from_slice(pixels);
        Some(canvas)
    }
    /// White everywhere.
    pub fn clear(&mut self) {
        self.pixels_mut().fill(255);
        self.layer = None;
    }
    /// Whether it is bare paper. What moves is none, though it may have been painted in white.
    pub fn is_blank(&self) -> bool { self.layer.is_none() && self.pixels.iter().all(|&b| b == 255) }
    /// Whether the other, of the same size, shows the same in the columns `x` and the rows `y`.
    pub fn same_within(&self, other: &Self, x: Range<usize>, y: Range<usize>) -> bool {
        let (materials, others) = (self.materials(), other.materials());
        self.dimensions() == other.dimensions() && y.into_iter().all(|y| {
            let cells = y * self.width + x.start..y * self.width + x.end;
            let colors = cells.start * 3..cells.end * 3;
            self.pixels[colors.clone()] == other.pixels[colors] && materials.map(|m| &m[cells.clone()]) == others.map(|m| &m[cells.clone()]) && self.same_anchors(other, cells)
        })
    }
    /// Whether the other is this very image, by where the two are kept.
    pub fn is(&self, other: &Self) -> bool {
        let moved = |c: &Self| c.moved().map(|moved| moved.cells.as_ptr());
        Arc::ptr_eq(&self.pixels, &other.pixels) && self.materials().map(<[u8]>::as_ptr) == other.materials().map(<[u8]>::as_ptr) && moved(self) == moved(other)
    }
    pub fn color(&self, x: usize, y: usize) -> Color {
        let i = (y * self.width + x) * 3;
        [self.pixels[i], self.pixels[i + 1], self.pixels[i + 2]]
    }
    /// What it takes of the history's room.
    pub(crate) fn bytes(&self) -> usize { self.pixels.len() + self.layer.as_ref().map_or(0, |layer| layer.cells.len() * if layer.moved.is_some() { 2 } else { 1 }) }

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
            let anchors = self.moved().is_some() || previous.is_some_and(|p| p.moved().is_some());
            if old == Some((row, materials)) && (!anchors || previous.is_some_and(|p| self.same_anchors(p, cells.clone()))) { continue; }
            let material = |x: usize| materials.map_or(0, |m| m[x]);
            let anchor = |x: usize| if anchors { self.cell(cells.start + x).1 } else { (0, 0) };
            let changed = |x: usize| old.is_none_or(|(old, m)| row[x * 3..x * 3 + 3] != old[x * 3..x * 3 + 3] || material(x) != m.map_or(0, |m| m[x]))
                || anchors && previous.is_some_and(|p| p.cell(cells.start + x).1 != anchor(x));
            let mut x = 0;
            while x < self.width {
                if !changed(x) { x += 1; continue; }
                let (start, color, kind) = (x, [row[x * 3], row[x * 3 + 1], row[x * 3 + 2]], (material(x), anchor(x)));
                x += 1;
                while x < self.width && row[x * 3..x * 3 + 3] == color && (material(x), anchor(x)) == kind && changed(x) { x += 1; }
                emit(Run { x: start, y, width: x - start, color, material: kind.0, anchor: kind.1 });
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
        let moved = self.moved();
        for (y, row) in cells.chunks_exact(self.width).enumerate() {
            let mut x = 0;
            while let Some(skip) = row[x..].iter().position(|&m| m != 0) {
                let start = x + skip;
                let (color, material, first) = (self.color(start, y), row[start], y * self.width);
                let anchor = |x: usize| moved.map_or((0, 0), |moved| moved.at(first + x));
                let from = anchor(start);
                x = start + 1;
                while x < self.width && row[x] == material && self.color(x, y) == color && anchor(x) == from { x += 1; }
                emit(Run { x: start, y, width: x - start, color, material, anchor: from });
            }
        }
    }
    pub fn digest(&self) -> [u8; 32] {
        *self.digest.get_or_init(|| match self.materials() {
            None => libpixcheck::sha256(&self.pixels),
            Some(cells) => {
                let mut all = [self.pixels.as_slice(), cells].concat();
                // A list of anchors that no pixel has any more makes no other picture.
                if let Some(moved) = self.moved().filter(|moved| moved.cells.iter().any(|&n| n != 0)) { all.extend((0..cells.len()).map(|i| moved.at(i)).flat_map(|(x, y)| [x.to_le_bytes(), y.to_le_bytes()]).flatten()); }
                libpixcheck::sha256(&all)
            }
        })
    }
    fn put(&mut self, x: i32, y: i32, color: Color) {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            let i = (y as usize * self.width + x as usize) * 3;
            if self.pixels[i..i + 3] != color { self.pixels_mut()[i..i + 3].copy_from_slice(&color); }
            if self.layer.is_some() { self.set_material(i / 3..i / 3 + 1, 0, (0, 0)); }
        }
    }
    /// Give some neighboring pixels a material that starts at an anchor, or 0 for none.
    fn set_material(&mut self, cells: Range<usize>, material: u8, anchor: Point) {
        let size = self.width * self.height;
        if self.layer.is_none() && material == 0 { return; }
        let anchor = if material == 0 || anchor == (0, 0) { 0 } else { self.anchor_number(anchor, size) };
        let layer = self.layer.get_or_insert_with(|| Layer { cells: Arc::new(vec![0; size]), count: 0, moved: None });
        if layer.cells[cells.clone()].iter().any(|&m| m != material) {
            self.digest.take();
            let old = &mut Arc::make_mut(&mut layer.cells)[cells.clone()];
            let had = old.iter().filter(|&&m| m != 0).count();
            old.fill(material);
            layer.count = layer.count - had + if material == 0 { 0 } else { cells.len() };
        }
        if let Some(moved) = layer.moved.as_mut().filter(|moved| moved.cells[cells.clone()].iter().any(|&n| n != anchor)) {
            self.digest.take();
            Arc::make_mut(&mut moved.cells)[cells].fill(anchor);
        }
        if layer.count == 0 { self.layer = None; }
    }
    /// The number of an anchor. There is room for 255 of them, more than what moves on a drawing in as many places at
    /// once; the pattern of one more starts at the canvas's corner.
    fn anchor_number(&mut self, anchor: Point, size: usize) -> u8 {
        let layer = self.layer.get_or_insert_with(|| Layer { cells: Arc::new(vec![0; size]), count: 0, moved: None });
        let moved = layer.moved.get_or_insert_with(|| Moved { cells: Arc::new(vec![0; size]), anchors: Vec::new() });
        if let Some(n) = moved.anchors.iter().position(|a| *a == anchor) { return n as u8 + 1; }
        if moved.anchors.len() == 255 {
            // Those that no pixel has any more make room.
            let mut used = [false; 256];
            for &n in moved.cells.iter() { used[usize::from(n)] = true; }
            let (mut kept, mut to) = (Vec::new(), [0; 256]);
            for (n, a) in moved.anchors.iter().enumerate().filter(|(n, _)| used[n + 1]) { kept.push(*a); to[n + 1] = kept.len() as u8; }
            for n in Arc::make_mut(&mut moved.cells) { *n = to[usize::from(*n)]; }
            moved.anchors = kept;
            if moved.anchors.len() == 255 { return 0; }
        }
        moved.anchors.push(anchor);
        moved.anchors.len() as u8
    }
    /// Paint some neighboring pixels of one row, which `Paint::fill` colors from the paint's anchor on.
    fn paint_row(&mut self, (y, columns): Row, paint: Paint, anchor: Point) {
        let first = y as usize * self.width + columns.start as usize;
        let cells = first..first + columns.len();
        let colors = cells.start * 3..cells.end * 3;
        if let Some(color) = paint.solid() {
            if self.pixels[colors.clone()].chunks_exact(3).any(|c| c != color) {
                for pixel in self.pixels_mut()[colors].chunks_exact_mut(3) { pixel.copy_from_slice(&color); }
            }
        } else {
            let row: Vec<u8> = columns.flat_map(|x| paint.fill(x - anchor.0, y - anchor.1)).collect();
            if self.pixels[colors.clone()] != row { self.pixels_mut()[colors].copy_from_slice(&row); }
        }
        if self.layer.is_some() || paint.material() != 0 { self.set_material(cells, paint.material(), anchor); }
    }
    /// Paint rows of a drawing on which this canvas has its first pixel at `corner`, as far as they lie on it. The
    /// paint starts at `anchor` of the drawing.
    pub fn paint_rows(&mut self, corner: Point, rows: &[Row], paint: Paint, anchor: Point) {
        let anchor = (anchor.0 - corner.0, anchor.1 - corner.1);
        for (y, x) in rows {
            let (y, from, to) = (y - corner.1, (x.start - corner.0).max(0), (x.end - corner.0).min(self.width as i32));
            if (0..self.height as i32).contains(&y) && from < to { self.paint_row((y, from..to), paint, anchor); }
        }
    }
    /// Copy what another canvas shows onto this one, with its first pixel at `at`, as far as `columns` and `rows` of this
    /// one reach.
    pub fn copy(&mut self, from: &Self, at: Point, (columns, rows): &Within) {
        let (left, right) = (columns.start.max(at.0).max(0), columns.end.min(at.0 + from.width as i32).min(self.width as i32));
        let (top, foot) = (rows.start.max(at.1).max(0), rows.end.min(at.1 + from.height as i32).min(self.height as i32));
        if left >= right { return; }
        let wide = (right - left) as usize;
        for y in top..foot {
            let (new, old) = (y as usize * self.width + left as usize, (y - at.1) as usize * from.width + (left - at.0) as usize);
            let pixels = &from.pixels[old * 3..(old + wide) * 3];
            if self.pixels[new * 3..(new + wide) * 3] != *pixels { self.pixels_mut()[new * 3..(new + wide) * 3].copy_from_slice(pixels); }
            if self.layer.is_none() && from.layer.is_none() { continue; }
            let mut x = 0;
            while x < wide {
                let (start, (material, anchor)) = (x, from.cell(old + x));
                x += 1;
                while x < wide && from.cell(old + x) == (material, anchor) { x += 1; }
                self.set_material(new + start..new + x, material, if material == 0 { (0, 0) } else { (anchor.0 + at.0, anchor.1 + at.1) });
            }
        }
    }
    /// The paint at a pixel, as near as its neighbors say, and its material.
    pub fn seen(&self, (x, y): (usize, usize)) -> (Paint, u8) {
        let kind = self.cell(y * self.width + x).0;
        (if kind == 0 { textures::guess((0..self.width, 0..self.height), |x, y| self.color(x, y), (x, y)) } else { Paint::plain(self.color(x, y)) }, kind)
    }
    /// Whether a fill with `paint` where `seen` is changes nothing.
    pub fn is_filled(paint: Paint, (now, kind): (Paint, u8)) -> bool {
        let material = paint.material();
        kind == material && (paint == now || material != 0 && materials::base(material, paint.color) == now.color)
    }
    /// The region of one paint round the pressed pixel: a wall of bricks is one region, whichever of
    /// its shades was pressed, and what moves is not one with a plain area of its color. The paint is `now` with its
    /// anchor, and `kind` the material.
    pub fn region(&self, (x, y): (usize, usize), (now, kind): (Paint, u8), anchor: Point) -> Region {
        let place = |x: usize, y: usize| (x as i32 - anchor.0, y as i32 - anchor.1);
        let is = |x: usize, y: usize| { let at = place(x, y); self.cell(y * self.width + x).0 == kind && self.color(x, y) == now.fill(at.0, at.1) };
        let mut seen = vec![false; self.width * self.height];
        let mut region = Region { cells: vec![false; self.width * self.height], columns: x..x + 1, rows: y..y + 1 };
        seen[y * self.width + x] = true;
        let (mut stack, mut specks) = (vec![(x, y)], Vec::new());
        while let Some((x, y)) = stack.pop() {
            // The paper that shows through crayon is no edge: what lies past a speck of it counts.
            if is(x, y) {
                region.cells[y * self.width + x] = true;
                region.columns = region.columns.start.min(x)..region.columns.end.max(x + 1);
                region.rows = region.rows.start.min(y)..region.rows.end.max(y + 1);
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
                    let at = place(nx, ny);
                    if now.leaves(at.0, at.1) || is(nx, ny) { stack.push((nx, ny)); }
                }
            }
        }
        // A speck goes with the crayon all round it. No two of them lie side by side.
        for (x, y) in specks {
            let inside = |x: usize, y: usize| x >= self.width || y >= self.height || region.cells[y * self.width + x];
            if inside(x.wrapping_sub(1), y) && inside(x + 1, y) && inside(x, y.wrapping_sub(1)) && inside(x, y + 1) { region.cells[y * self.width + x] = true; }
        }
        region
    }
    /// Paint letters: `runs` say how much of each pixel, of 15, they cover, row by row of an area
    /// `width` wide that starts at `(x, y)`. The edge of what moves is a pixel's edge.
    pub fn letters(&mut self, at: Point, width: usize, runs: impl Iterator<Item = (u8, usize)>, paint: Paint) { self.letters_from(at, width, runs, paint, (0, 0)); }
    /// The same with a paint that starts at an anchor.
    pub fn letters_from(&mut self, (x, y): Point, width: usize, runs: impl Iterator<Item = (u8, usize)>, paint: Paint, anchor: Point) {
        let mut next = 0;
        for (level, count) in runs {
            let run = next..next + count;
            next = run.end;
            if level == 0 { continue; }
            if level == 15 {
                // All of a pixel is the paint's, a row at a time.
                let mut from = run.start;
                while from < run.end {
                    let (row, column) = (from / width, from % width);
                    let to = run.end.min((row + 1) * width);
                    let within = |at: i32| at.clamp(0, self.width as i32);
                    let (py, left, right) = (y + row as i32, within(x + column as i32), within(x + (column + to - from) as i32));
                    if (0..self.height as i32).contains(&py) && left < right { self.paint_row((py, left..right), paint, anchor); }
                    from = to;
                }
                continue;
            }
            for i in run {
                let (px, py) = (x + (i % width) as i32, y + (i / width) as i32);
                if px < 0 || py < 0 || px as usize >= self.width || py as usize >= self.height { continue; }
                let at = py as usize * self.width + px as usize;
                if paint.material() != 0 || self.materials().is_some_and(|m| m[at] != 0) {
                    if level >= 8 { self.paint_row((py, px..px + 1), paint, anchor); }
                    continue;
                }
                let (over, under) = (paint.fill(px - anchor.0, py - anchor.1), self.color(px as usize, py as usize));
                let part = u16::from(level);
                self.put(px, py, core::array::from_fn(|c| ((u16::from(over[c]) * part + u16::from(under[c]) * (15 - part) + 7) / 15) as u8));
            }
        }
    }
}

/// Painting straight on a canvas and comparing two, for tests: the app paints through its drawing's things (`scene`), and
/// goes by what these are (`Drawing::state`).
#[cfg(test)]
#[allow(dead_code)]
impl Canvas {
    /// Whether the other shows the same picture, movement included.
    pub fn same(&self, other: &Self) -> bool { self.pixels == other.pixels && self.materials() == other.materials() && self.same_anchors(other, 0..self.width * self.height) }
    fn within(&self) -> Within { (0..self.width as i32, 0..self.height as i32) }
    /// Paint along a path, with a round pen that is `width` pixels wide.
    pub fn stroke(&mut self, points: &[Point], width: i32, paint: Paint) {
        for row in shape::stroke(points, width, paint, &self.within()) { self.paint_row(row, paint, (0, 0)); }
    }
    /// Paint a line or a shape.
    pub fn shape(&mut self, shape: &shape::Shape, paint: Paint) {
        for (paint, rows) in shape.layers(paint, &self.within()) {
            for row in rows { self.paint_row(row, paint, (0, 0)); }
        }
    }
    /// Pencil: a line one pixel wide through the points.
    pub fn pencil(&mut self, points: &[Point], color: Color) { self.stroke(points, 1, Paint::plain(color)); }
    pub fn brush(&mut self, points: &[Point], width: i32, color: Color) { self.stroke(points, width, Paint::plain(color)); }
    /// Eraser: a brush in the paper's white.
    pub fn erase(&mut self, points: &[Point], width: i32) { self.brush(points, width, [255; 3]); }
    /// Fill: replace the pressed pixel's four-connected color region.
    pub fn fill(&mut self, point: Point, color: Color) { self.fill_with(point, Paint::plain(color)); }
    fn thin(&mut self, tool: usize, points: [Point; 2], color: Color) { self.shape(&shape::Shape::new(tool, shape::Style::Outline, 1, &points), Paint::plain(color)); }
    /// A line one pixel wide, from press to release.
    pub fn line(&mut self, press: Point, release: Point, color: Color) { self.thin(shape::LINE, [press, release], color); }
    /// A one pixel wide outline with press and release as opposite corners.
    pub fn rectangle(&mut self, a: Point, b: Point, color: Color) { self.thin(shape::RECTANGLE, [a, b], color); }
    /// A one pixel wide outline round the press, with the whole part of the distance to the release as its radius.
    pub fn circle(&mut self, press: Point, release: Point, color: Color) { self.thin(shape::CIRCLE, [press, release], color); }
    /// Paint the region round the pressed pixel.
    pub fn fill_with(&mut self, (x, y): Point, paint: Paint) {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height { return; }
        let at = (x as usize, y as usize);
        let seen = self.seen(at);
        if Self::is_filled(paint, seen) { return; }
        let region = self.region(at, seen, (0, 0));
        self.paint_rows((0, 0), &region.runs(self.width), paint, (0, 0));
    }
    pub fn preview(&self, points: &[Point], draw: impl FnOnce(&mut Self, &[Point])) -> Self {
        let mut image = self.clone();
        draw(&mut image, points);
        image
    }
}

/// Completed canvas states. Push once when an operation is complete, including
/// a stroke or shape on release, a fill, New, or a successfully opened image.
pub struct History<T: Kept = Canvas> {
    base: T,
    past: Vec<T>,
    future: Vec<T>,
}
/// A state that a history keeps: a canvas, or something that shows one.
pub trait Kept: Clone {
    fn canvas(&self) -> &Canvas;
    fn grow(&mut self, width: usize, height: usize);
    /// What it takes of the history's room beside the state before it.
    fn bytes(&self, before: Option<&Self>) -> usize;
    /// The SHA-256 of all that it holds, also what no pixel shows.
    fn state(&self) -> [u8; 32];
}
impl Kept for Canvas {
    fn canvas(&self) -> &Canvas { self }
    fn grow(&mut self, width: usize, height: usize) { Canvas::grow(self, width, height); }
    fn bytes(&self, _: Option<&Self>) -> usize { Canvas::bytes(self) }
    fn state(&self) -> [u8; 32] { self.digest() }
}
impl<T: Kept> History<T> {
    const BYTE_BUDGET: usize = 32 * 1024 * 1024;
    fn drop_oldest(&mut self) {
        if !self.past.is_empty() { self.base = self.past.remove(0); }
        else { self.future.remove(0); }
    }
    fn states(&self) -> usize { 1 + self.past.len() + self.future.len() }
    pub fn new(base: T) -> Self {
        Self { base, past: Vec::new(), future: Vec::new() }
    }
    pub fn grow(&mut self, width: usize, height: usize) {
        let (w,h) = self.canvas().canvas().dimensions();
        let each = if core::iter::once(&self.base).chain(&self.past).chain(&self.future).any(|c| c.canvas().layer.is_some()) { 4 } else { 3 };
        let bytes = width.max(w).saturating_mul(height.max(h)).saturating_mul(each);
        // Retain the current drawing even when it alone exceeds the budget.
        // Discard old snapshots before allocating padded replacements.
        while self.states() > 1 && bytes.saturating_mul(self.states()) > Self::BYTE_BUDGET { self.drop_oldest(); }
        self.base.grow(width, height);
        for canvas in self.past.iter_mut().chain(self.future.iter_mut()) { canvas.grow(width, height); }
    }
    pub fn clean_after_grow(&self, width: usize, height: usize, clean: [u8; 32]) -> Option<[u8; 32]> {
        let mut state = core::iter::once(&self.base).chain(self.past.iter()).chain(self.future.iter())
            .find(|state| state.state() == clean)?.clone();
        state.grow(width, height);
        Some(state.state())
    }
    pub fn canvas(&self) -> &T { self.past.last().unwrap_or(&self.base) }
    pub fn undo_depth(&self) -> usize { self.past.len() }
    pub fn redo_depth(&self) -> usize { self.future.len() }
    pub fn push(&mut self, canvas: T) {
        self.future.clear();
        self.past.push(canvas);
        while self.states() > 1 && (self.past.len() > 32 || {
            let states: Vec<&T> = core::iter::once(&self.base).chain(self.past.iter()).collect();
            states.iter().enumerate().map(|(i, state)| state.bytes(i.checked_sub(1).map(|i| states[i]))).sum::<usize>() > Self::BYTE_BUDGET
        }) {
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
