//! The letters of a text as a drawing keeps them: how much of each pixel they cover, in runs of one value
//! (`libcollab::coverage`), and what any part of them comes to, in the size that they were written in and in another.
//!
//! A run says nothing about where it lies. So each part of a text has a list of the pixels that every 64th of its bytes
//! begins with, and a map of the squares of 8 pixels that have any letter, both made once, when somebody first looks. With
//! the list a small window on a long text costs what the window has, and with the map one where nothing is costs nothing.
use super::{Area, Grid, Point, WHOLE};
use libcollab::coverage::{self, FULL};
use std::sync::{Arc, OnceLock};

/// A place in the list for so many bytes.
const STEP: usize = 64;
/// The side of a square of the map.
const SQUARE: i32 = 8;

/// Part of a text: an area of the drawing, and how much of each of its pixels the letters cover.
#[derive(Clone)]
pub struct Part {
    pub area: Area,
    pub bytes: Arc<[u8]>,
    /// The first pixel of some runs, in order, and the byte that each of these begins at.
    places: OnceLock<Box<[(u32, u32)]>>,
    /// Which squares have any of the letters, a bit for each, row by row.
    squares: OnceLock<Box<[u64]>>,
}
impl PartialEq for Part { fn eq(&self, other: &Self) -> bool { self.area == other.area && self.bytes == other.bytes } }
impl Part {
    pub fn new(area: Area, bytes: Arc<[u8]>) -> Self { Self { area, bytes, places: OnceLock::new(), squares: OnceLock::new() } }
    fn places(&self) -> &[(u32, u32)] {
        self.places.get_or_init(|| {
            let (mut pixel, mut byte, mut next) = (0, 0, 0);
            let mut places = Vec::with_capacity(self.bytes.len() / STEP + 1);
            for (_, count) in coverage::runs(&self.bytes) {
                if byte >= next { places.push((pixel as u32, byte as u32)); next = byte + STEP; }
                (pixel, byte) = (pixel + count, byte + if count > 15 { 2 } else { 1 });
            }
            places.into()
        })
    }
    /// How many words a row of the map has.
    fn stride(&self) -> usize { (self.area.w as usize).div_ceil(SQUARE as usize).div_ceil(64) }
    fn squares(&self) -> &[u64] {
        self.squares.get_or_init(|| {
            let (wide, stride, side) = (self.area.w as usize, self.stride(), SQUARE as usize);
            let mut squares = vec![0; stride * (self.area.h as usize).div_ceil(side)];
            let mut at = 0;
            for (level, count) in coverage::runs(&self.bytes) {
                let end = at + count;
                while level > 0 && at < end {
                    let (x, y) = (at % wide, at / wide);
                    let many = (wide - x).min(end - at);
                    for i in x / side..=(x + many - 1) / side { squares[y / side * stride + i / 64] |= 1 << (i % 64); }
                    at += many;
                }
                at = end;
            }
            squares.into()
        })
    }
    /// Whether the letters cover any of an area.
    fn covers(&self, of: Area) -> bool {
        let part = self.area.shared(of);
        if part.is_empty() { return false; }
        let (x, y) = (part.x - self.area.x, part.y - self.area.y);
        let (squares, stride) = (self.squares(), self.stride());
        let mut edge = false;
        for j in y / SQUARE..=(y + part.h - 1) / SQUARE {
            for i in x / SQUARE..=(x + part.w - 1) / SQUARE {
                if squares[j as usize * stride + i as usize / 64] >> (i % 64) & 1 == 0 { continue; }
                let end = |at: i32, all: i32| ((at + 1) * SQUARE).min(all);
                if i * SQUARE >= x && j * SQUARE >= y && end(i, self.area.w) <= x + part.w && end(j, self.area.h) <= y + part.h { return true; }
                edge = true;
            }
        }
        // Some lie in a square that the area has a part of.
        edge && self.rows(part, |_, _, _| true)
    }
    /// The runs of what is covered among the pixels from one number to another: how much, and which. Until `to` has enough.
    fn runs(&self, from: usize, end: usize, mut to: impl FnMut(u8, usize, usize) -> bool) -> bool {
        let places = self.places();
        let Some(&(pixel, byte)) = places.partition_point(|place| place.0 as usize <= from).checked_sub(1).and_then(|i| places.get(i)) else { return false };
        let mut at = pixel as usize;
        for (level, count) in coverage::runs(&self.bytes[byte as usize..]) {
            if at >= end { break; }
            let next = at + count;
            if level > 0 && next > from && to(level, at.max(from), next.min(end)) { return true; }
            at = next;
        }
        false
    }
    /// The same for each row of an area, with the place of its first pixel there.
    fn rows(&self, of: Area, mut to: impl FnMut(Point, u8, usize) -> bool) -> bool {
        let part = self.area.shared(of);
        if part.is_empty() { return false; }
        let (wide, left) = (self.area.w as usize, (part.x - self.area.x) as usize);
        (part.y..part.y + part.h).any(|y| {
            let row = (y - self.area.y) as usize * wide;
            self.runs(row + left, row + left + part.w as usize, |level, from, end| to((self.area.x + (from - row) as i32, y), level, end - from))
        })
    }
}
/// How much letters cover of each pixel of an area, in their own size.
pub(super) fn levels(parts: &[Part], area: Area) -> Grid<u8> {
    let mut levels = Grid::new(area, 0u8);
    for part in parts {
        part.rows(area, |at, level, many| {
            if let Some(i) = levels.at(at) { levels.cells[i..i + many].fill(level); }
            false
        });
    }
    levels
}
/// Whether they cover any of an area.
fn any(parts: &[Part], area: Area) -> bool { parts.iter().any(|part| part.covers(area)) }

/// Where some new pixels lie among the old ones of a side that was `from` long and is `to` long: each has a few places, as
/// many for all of them.
struct Places { from: i64, to: i64, many: i64, part: std::ops::Range<i32> }
impl Places {
    fn new(from: i32, to: i32, part: std::ops::Range<i32>) -> Self {
        let (from, to) = (i64::from(from), i64::from(to));
        Self { from, to, many: ((from + to - 1) / to).clamp(1, 16), part }
    }
    /// One of them, in 256ths of an old pixel.
    fn place(&self, i: i32, n: i64) -> i64 { ((2 * (i64::from(i) * self.many + n) + 1) * self.from * 128 / (self.to * self.many) - 128).clamp(0, (self.from - 1) * 256) }
    /// The first old pixel that they need, and how many.
    fn needs(&self) -> (i32, i32) {
        let (first, last) = (self.place(self.part.start, 0) >> 8, self.place(self.part.end - 1, self.many - 1) >> 8);
        (first as i32, ((last + 1).min(self.from - 1) + 1 - first) as i32)
    }
    /// The most old pixels that they take something from: of a side that gets much shorter only a few.
    fn most(&self) -> i64 { i64::from(self.needs().1).min(2 * self.many * self.part.len() as i64) }
    /// Those old pixels, in order, and all the places: each by the first of the two pixels that it lies between, as a
    /// number in that list, and how far from there, in 256ths.
    fn all(&self) -> (Vec<i32>, Vec<(usize, i32)>) {
        let mut old: Vec<i32> = Vec::with_capacity(self.most() as usize);
        let places = self.part.clone().flat_map(|i| (0..self.many).map(move |n| (i, n))).map(|(i, n)| {
            let place = self.place(i, n);
            let (at, last) = ((place >> 8) as i32, self.from as i32 - 1);
            for at in at..=(at + 1).min(last) { if old.last().is_none_or(|old| *old < at) { old.push(at); } }
            (old.len() - 1 - usize::from(old[old.len() - 1] > at), (place & 255) as i32)
        }).collect();
        (old, places)
    }
}
/// The pixels in the box `from` that a part of the box `to` takes its own from.
fn source(from: Area, to: Area, part: Area) -> (Places, Places, Area) {
    let columns = Places::new(from.w, to.w, part.x - to.x..part.x - to.x + part.w);
    let rows = Places::new(from.h, to.h, part.y - to.y..part.y - to.y + part.h);
    let ((x, w), (y, h)) = (columns.needs(), rows.needs());
    (columns, rows, Area::new(from.x + x, from.y + y, w, h))
}
/// Whether letters of the box `from` can cover any of a part of the box `to` when they fill that. Where they cannot, they
/// do not.
pub fn reach(parts: &[Part], from: Area, to: Area, part: Area) -> bool {
    if part.is_empty() { return false; }
    if (from.w, from.h) == (to.w, to.h) { return any(parts, part.moved((from.x - to.x, from.y - to.y))); }
    any(parts, source(from, to, part).2)
}
/// How much letters cover of the pixels that some rows and some columns have in common, both in order.
fn crossings(parts: &[Part], columns: &[i32], rows: &[i32]) -> Vec<u8> {
    let mut levels = vec![0; columns.len() * rows.len()];
    let (Some(&first), Some(&last)) = (columns.first(), columns.last()) else { return levels };
    for (&y, line) in rows.iter().zip(levels.chunks_exact_mut(columns.len())) {
        for part in parts {
            part.rows(Area::new(first, y, last + 1 - first, 1), |(x, _), level, many| {
                let at = |x: i32| columns.partition_point(|column| *column < x);
                line[at(x)..at(x + many as i32)].fill(level);
                false
            });
        }
    }
    levels
}
/// The levels of the box `from` in another size, for a part of the box `to`: between the pixels when it grows, with the
/// edges as sharp as they were, and the mean of some of those that a pixel stands for when it shrinks. That takes memory
/// for the pixels that it looks at, at most `WHOLE` at once, and not for the bare room between letters that lie far apart.
pub fn scaled(parts: &[Part], from: Area, to: Area, part: Area) -> Vec<u8> {
    let (columns, rows, area) = source(from, to, part);
    if columns.most() * rows.most() > WHOLE && (part.w > 1 || part.h > 1) {
        // One half after the other: first the rows, and then the pixels of one.
        let (first, second) = if part.h > 1 { let h = part.h / 2; (Area { h, ..part }, Area::new(part.x, part.y + h, part.w, part.h - h)) } else { let w = part.w / 2; (Area { w, ..part }, Area::new(part.x + w, part.y, part.w - w, 1)) };
        let mut new = scaled(parts, from, to, first);
        new.append(&mut scaled(parts, from, to, second));
        return new;
    }
    let ((across, right), (down, below)) = (columns.all(), rows.all());
    let (wide, foot) = (across.len(), down.len() - 1);
    let old = if (wide as i32, foot as i32 + 1) == (area.w, area.h) { levels(parts, area).cells } else {
        let on = |old: Vec<i32>, first: i32| old.into_iter().map(|at| at + first).collect::<Vec<_>>();
        crossings(parts, &on(across, from.x), &on(down, from.y))
    };
    let size = part.w as usize * part.h as usize;
    // Where all are the same, so are the new ones.
    if let Some(&one) = old.first().filter(|&&one| (one == 0 || one == FULL) && old.iter().all(|&level| level == one)) { return vec![one; size]; }
    let grows = (i64::from(to.w) * 256 / i64::from(from.w).max(1)).max(i64::from(to.h) * 256 / i64::from(from.h).max(1)).max(256);
    let samples = columns.many * rows.many;
    let mut new = Vec::with_capacity(size);
    // What the old columns come to in a new row, and the last of them once more, for a place in it to have one beside it.
    let mut line = vec![0i32; wide + 1];
    for places in below.chunks_exact(rows.many as usize) {
        line.fill(0);
        for &(j, v) in places {
            let (above, below) = (&old[j * wide..][..wide], &old[(j + 1).min(foot) * wide..][..wide]);
            for ((sum, a), b) in line.iter_mut().zip(above).zip(below) { *sum += i32::from(*a) * (256 - v) + i32::from(*b) * v; }
        }
        line[wide] = line[wide - 1];
        for places in right.chunks_exact(columns.many as usize) {
            let sum: i32 = places.iter().map(|&(i, u)| line[i] * (256 - u) + line[i + 1] * u).sum();
            // Fifteenths of 65536, spread about the middle by as much as it grows.
            let mean = if samples == 1 { i64::from(sum) } else { i64::from(sum) / samples };
            let half = 15 * 32768;
            new.push((((mean - half) * grows / 256 + half + 32768) >> 16).clamp(0, 15) as u8);
        }
    }
    new
}
