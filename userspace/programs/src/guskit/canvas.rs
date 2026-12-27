//! Pure RGB canvas: some rectangle of a drawing, pixel by pixel. Coordinates outside the canvas are clipped.
//!
//! What moves lies in a second layer beside the pixels, which a canvas has only while something on
//! it does: the number of each pixel's material (`materials`), or 0. The pixel's color is then the
//! one that the material was painted with. A shape that was moved took its paint along, so a pattern
//! starts at an anchor: a pixel shows what the pattern has at its place less the anchor. A piece of a drawing's paper
//! has the number `BARE` where nothing was painted, so that the paper's own color shows there.
//!
//! A canvas can also stand for a drawing seen from far off (`far_off`), with a pixel for a square of 2 to the power of
//! `far` pixels of the drawing. Patterns are then sampled that far apart, or are their mean color.
extern crate alloc;
use self::alloc::{sync::Arc, vec, vec::Vec};
use core::ops::Range;
use std::sync::OnceLock;

#[path = "textures.rs"] pub mod textures;
#[path = "materials.rs"] pub mod materials;
#[path = "shape.rs"] pub mod shape;
use shape::{Row, Within};
use textures::Paint;

/// The number, in the layer of materials, of a pixel that shows the paper itself.
pub const BARE: u8 = 255;

pub type Color = [u8; 3];
pub type Point = (i32, i32);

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

#[derive(Clone)]
pub struct Canvas {
    width: usize,
    height: usize,
    pixels: Arc<Vec<u8>>,
    layer: Option<Layer>,
    far: u8,
    digest: OnceLock<[u8; 32]>,
}
impl Canvas {
    /// One for a drawing seen from far off.
    pub fn far_off(width: usize, height: usize, far: u8) -> Self { Self { far, ..Self::new(width, height) } }
    /// One on which nothing was painted.
    pub fn bare(width: usize, height: usize) -> Self {
        let mut canvas = Self::new(width, height);
        canvas.layer = Some(Layer { cells: Arc::new(vec![BARE; width * height]), count: width * height, moved: None });
        canvas
    }
    /// Whether nothing is painted on it.
    pub fn is_bare(&self) -> bool { self.materials().is_some_and(|cells| cells.iter().all(|&m| m == BARE)) }
    /// The smallest part of it with all that is painted.
    pub fn painted(&self) -> Option<Within> {
        let Some(cells) = self.materials() else { return Some((0..self.width as i32, 0..self.height as i32)).filter(|_| self.width * self.height > 0) };
        let mut found: Option<Within> = None;
        for (y, row) in cells.chunks_exact(self.width).enumerate() {
            let Some(first) = row.iter().position(|&m| m != BARE) else { continue };
            let (first, last, y) = (first as i32, row.iter().rposition(|&m| m != BARE).unwrap_or(first) as i32 + 1, y as i32);
            let (x, rows) = found.unwrap_or((first..last, y..y));
            found = Some((x.start.min(first)..x.end.max(last), rows.start..y + 1));
        }
        found
    }
    /// Take what was painted there away.
    pub fn wipe(&mut self, corner: Point, rows: &[Row]) {
        for (y, x) in rows {
            let (y, from, to) = (y - corner.1, (x.start - corner.0).max(0), (x.end - corner.0).min(self.width as i32));
            if !(0..self.height as i32).contains(&y) || from >= to { continue; }
            let first = y as usize * self.width;
            let cells = first + from as usize..first + to as usize;
            self.pixels_mut()[cells.start * 3..cells.end * 3].fill(255);
            self.set_material(cells, BARE, (0, 0));
        }
    }
    /// A white, row-major RGB canvas.
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            layer: None,
            far: 0,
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
        let anchor = if matches!(material, 0 | BARE) || anchor == (0, 0) { 0 } else { self.anchor_number(anchor, size) };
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
            let far = self.far;
            let row: Vec<u8> = columns.flat_map(|x| paint.fill((x - anchor.0) << far, (y - anchor.1) << far)).collect();
            if self.pixels[colors.clone()] != row { self.pixels_mut()[colors].copy_from_slice(&row); }
        }
        if self.layer.is_some() || paint.material() != 0 { self.set_material(cells, paint.material(), anchor); }
    }
    /// Paint rows of a drawing on which this canvas has its first pixel at `corner`, as far as they lie on it. The
    /// paint starts at `anchor` of the drawing.
    pub fn paint_rows(&mut self, corner: Point, rows: &[Row], paint: Paint, anchor: Point) {
        let anchor = (anchor.0 - corner.0, anchor.1 - corner.1);
        let paint = self.seen_so(paint);
        for (y, x) in rows {
            let (y, from, to) = (y - corner.1, (x.start - corner.0).max(0), (x.end - corner.0).min(self.width as i32));
            if (0..self.height as i32).contains(&y) && from < to { self.paint_row((y, from..to), paint, anchor); }
        }
    }
    /// A paint as it looks from as far off as this canvas is.
    fn seen_so(&self, paint: Paint) -> Paint { if self.far > 1 && paint.material() == 0 { Paint::plain(paint.mean()) } else { paint } }
    /// Give neighboring pixels of the row `y` of a drawing, from `x` on, a color each; `corner` is this one's first pixel.
    pub fn color_row(&mut self, corner: Point, y: i32, x: i32, colors: &[Color]) {
        let (y, from, to) = (y - corner.1, (x - corner.0).max(0), (x - corner.0 + colors.len() as i32).min(self.width as i32));
        if !(0..self.height as i32).contains(&y) || from >= to { return; }
        let cells = y as usize * self.width + from as usize..y as usize * self.width + to as usize;
        let colors = &colors[(from + corner.0 - x) as usize..][..cells.len()];
        for (pixel, color) in self.pixels_mut()[cells.start * 3..cells.end * 3].chunks_exact_mut(3).zip(colors) { pixel.copy_from_slice(color); }
        if self.layer.is_some() { self.set_material(cells, 0, (0, 0)); }
    }
    /// It at half its size, each pixel the mean of four. Where some of these move, the pixel does if more than half of
    /// them do, or half of them and that is not the paper, whose material is `ground`.
    pub fn halved(&self, ground: u8) -> Self {
        let (w, h) = (self.width / 2, self.height / 2);
        let mut half = Self::new(w, h);
        let four = |x: usize, y: usize| [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(i, j)| (2 * y + j) * self.width + 2 * x + i);
        let mean = |cells: &[usize]| -> Color { core::array::from_fn(|c| { let sum: usize = cells.iter().map(|i| usize::from(self.pixels[i * 3 + c])).sum(); ((sum + cells.len() / 2) / cells.len()) as u8 }) };
        let pixels = half.pixels_mut();
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                // Every sum of four in one: this is most of what a view from far off costs.
                let (a, b) = ((2 * y * self.width + 2 * x) * 3, ((2 * y + 1) * self.width + 2 * x) * 3);
                let (up, down) = (&self.pixels[a..a + 6], &self.pixels[b..b + 6]);
                for c in 0..3 { pixels[i + c] = ((u16::from(up[c]) + u16::from(up[c + 3]) + u16::from(down[c]) + u16::from(down[c + 3]) + 2) / 4) as u8; }
            }
        }
        if self.layer.is_none() { return half; }
        for y in 0..h {
            for x in 0..w {
                let all = four(x, y);
                let kinds = all.map(|i| self.cell(i));
                if kinds.iter().all(|k| k.0 == 0) { continue; }
                let moving: Vec<usize> = all.into_iter().zip(kinds).filter(|(_, k)| k.0 != 0).map(|(i, _)| i).collect();
                let own = moving.iter().copied().find(|i| self.cell(*i).0 != ground);
                let row = [(y as i32, x as i32..x as i32 + 1)];
                match own.or(moving.first().copied()).filter(|_| moving.len() > 2 || moving.len() == 2 && own.is_some()) {
                    Some(i) => {
                        let (material, (ax, ay)) = self.cell(i);
                        half.pixels_mut()[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&self.pixels[i * 3..i * 3 + 3]);
                        half.set_material(y * w + x..y * w + x + 1, material, (ax.div_euclid(2), ay.div_euclid(2)));
                    }
                    None => {
                        let still: Vec<usize> = all.into_iter().filter(|i| self.cell(*i).0 == 0).collect();
                        half.paint_rows((0, 0), &row, Paint::plain(mean(&still)), (0, 0));
                    }
                }
            }
        }
        half
    }
    /// It as it looks from far off, a pixel for each square of 2 to the power of `far`: a pixel has the mean of what is
    /// painted there, or what moves there if most of that does, and is bare where less than a quarter is painted.
    pub fn smaller(&self, far: u8) -> Self {
        let side = 1usize << far;
        let (w, h) = (self.width >> far, self.height >> far);
        let mut small = Self::bare(w, h);
        for y in 0..h {
            for x in 0..w {
                let (mut sum, mut still, mut moving) = ([0u32; 3], 0, Vec::new());
                for i in (y * side..(y + 1) * side).flat_map(|j| (x * side..(x + 1) * side).map(move |i| j * self.width + i)) {
                    match self.cell(i) {
                        (BARE, _) => {}
                        (0, _) => { still += 1; for (sum, one) in sum.iter_mut().zip(&self.pixels[i * 3..i * 3 + 3]) { *sum += u32::from(*one); } }
                        (material, anchor) => moving.push((material, anchor, [self.pixels[i * 3], self.pixels[i * 3 + 1], self.pixels[i * 3 + 2]])),
                    }
                }
                if (still as usize + moving.len()) * 4 < side * side { continue; }
                let row = [(y as i32, x as i32..x as i32 + 1)];
                match moving.get(moving.len() / 2).filter(|_| moving.len() >= still as usize) {
                    Some((material, (ax, ay), color)) => if let Some(paint) = Paint::moving(*material, *color) { small.paint_rows((0, 0), &row, paint, (ax >> far, ay >> far)); },
                    None => small.paint_rows((0, 0), &row, Paint::plain(sum.map(|sum| ((sum + still / 2) / still) as u8)), (0, 0)),
                }
            }
        }
        small
    }
    /// Copy what another canvas shows onto this one, with its first pixel at `at`, as far as `columns` and `rows` of this
    /// one reach. What is bare there leaves this one as it is.
    pub fn copy(&mut self, from: &Self, at: Point, (columns, rows): &Within) {
        let (left, right) = (columns.start.max(at.0).max(0), columns.end.min(at.0 + from.width as i32).min(self.width as i32));
        let (top, foot) = (rows.start.max(at.1).max(0), rows.end.min(at.1 + from.height as i32).min(self.height as i32));
        if left >= right { return; }
        let wide = (right - left) as usize;
        for y in top..foot {
            let (new, old) = (y as usize * self.width + left as usize, (y - at.1) as usize * from.width + (left - at.0) as usize);
            let mut x = 0;
            while x < wide {
                let (start, (material, anchor)) = (x, from.cell(old + x));
                if from.layer.is_none() { x = wide; } else { x += 1; }
                while x < wide && from.cell(old + x) == (material, anchor) { x += 1; }
                if material == BARE { continue; }
                let pixels = &from.pixels[(old + start) * 3..(old + x) * 3];
                if self.pixels[(new + start) * 3..(new + x) * 3] != *pixels { self.pixels_mut()[(new + start) * 3..(new + x) * 3].copy_from_slice(pixels); }
                if self.layer.is_some() || material != 0 { self.set_material(new + start..new + x, material, if material == 0 { (0, 0) } else { (anchor.0 + at.0, anchor.1 + at.1) }); }
            }
        }
    }
    /// The paint at a place of the drawing, as near as its neighbors say, and its material; `corner` is this one's first
    /// pixel.
    pub fn seen(&self, corner: Point, (x, y): Point) -> (Paint, u8) {
        let color = |x: i32, y: i32| self.color((x - corner.0) as usize, (y - corner.1) as usize);
        let kind = self.cell((y - corner.1) as usize * self.width + (x - corner.0) as usize).0;
        (if kind == 0 { textures::guess((corner.0..corner.0 + self.width as i32, corner.1..corner.1 + self.height as i32), color, (x, y)) } else { Paint::plain(color(x, y)) }, kind)
    }
    /// Whether a fill with `paint` where `seen` is changes nothing.
    pub fn is_filled(paint: Paint, (now, kind): (Paint, u8)) -> bool {
        let material = paint.material();
        kind == material && (paint == now || material != 0 && materials::held(material, paint.color) == now.color)
    }
    /// Paint letters: `runs` say how much of each pixel, of 15, they cover, row by row of an area
    /// `width` wide that starts at `(x, y)`, with a paint that starts at an anchor. The edge of what moves is a pixel's
    /// edge.
    pub fn letters_from(&mut self, (x, y): Point, width: usize, runs: impl Iterator<Item = (u8, usize)>, paint: Paint, anchor: Point) {
        let paint = self.seen_so(paint);
        let far = self.far;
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
                let (over, under) = (paint.fill((px - anchor.0) << far, (py - anchor.1) << far), self.color(px as usize, py as usize));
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
    fn thin(&mut self, tool: usize, points: [Point; 2], color: Color) { self.shape(&shape::Shape::new(tool, shape::Style::Outline, 1, &points), Paint::plain(color)); }
    /// A line one pixel wide, from press to release.
    pub fn line(&mut self, press: Point, release: Point, color: Color) { self.thin(shape::LINE, [press, release], color); }
    /// A one pixel wide outline with press and release as opposite corners.
    pub fn rectangle(&mut self, a: Point, b: Point, color: Color) { self.thin(shape::RECTANGLE, [a, b], color); }
    /// A one pixel wide outline round the press, with the whole part of the distance to the release as its radius.
    pub fn circle(&mut self, press: Point, release: Point, color: Color) { self.thin(shape::CIRCLE, [press, release], color); }
    pub fn preview(&self, points: &[Point], draw: impl FnOnce(&mut Self, &[Point])) -> Self {
        let mut image = self.clone();
        draw(&mut image, points);
        image
    }
}

/// Completed states of a drawing. Push once when an operation is complete, including
/// a stroke or shape on release, a fill, New, or a successfully opened image.
pub struct History<T: Kept = Canvas> {
    base: T,
    past: Vec<T>,
    future: Vec<T>,
}
/// A state that a history keeps.
pub trait Kept: Clone {
    /// The bytes that it takes beside another state, which is kept anyway.
    fn beside(&self, other: &Self) -> usize;
}
impl Kept for Canvas {
    fn beside(&self, other: &Self) -> usize { if self.is(other) { 0 } else { self.bytes() } }
}
impl<T: Kept> History<T> {
    /// What the states may take beside the present one and the one before it. That one always stays, however large the
    /// picture is that somebody has just removed.
    const BYTE_BUDGET: usize = 32 * 1024 * 1024;
    fn drop_oldest(&mut self) {
        if !self.past.is_empty() { self.base = self.past.remove(0); }
        else { self.future.remove(0); }
    }
    fn states(&self) -> usize { 1 + self.past.len() + self.future.len() }
    pub fn new(base: T) -> Self {
        Self { base, past: Vec::new(), future: Vec::new() }
    }
    pub fn canvas(&self) -> &T { self.past.last().unwrap_or(&self.base) }
    pub fn undo_depth(&self) -> usize { self.past.len() }
    pub fn redo_depth(&self) -> usize { self.future.len() }
    pub fn push(&mut self, canvas: T) {
        self.future.clear();
        self.past.push(canvas);
        while self.states() > 1 && (self.past.len() > 32 || {
            let states: Vec<&T> = core::iter::once(&self.base).chain(self.past.iter()).collect();
            states[..states.len() - 1].windows(2).map(|pair| pair[0].beside(pair[1])).sum::<usize>() > Self::BYTE_BUDGET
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
