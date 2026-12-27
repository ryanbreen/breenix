//! A connected piece of slime or lava, as the Pull tool takes hold of it: which pixels go with it,
//! and what shows in its place while it is pulled away.
use super::{canvas::Canvas, living::{self, Kind}, Clip, Point};
use std::collections::BTreeMap;

/// How far from a press the nearest piece may lie, in image pixels.
const NEAR: i32 = 6;
/// How far outside a piece the colors that show in its place are looked for: beyond the outline that
/// a drawing often has round it.
const ROUND: std::ops::Range<u16> = 14..40;
/// A color is one of those with at least one in so many of the pixels there, if those are more than half of them: a glow
/// or a sky has many colors, each of them rare.
const COMMON: usize = 50;

#[derive(PartialEq)]
pub struct Piece {
    pub material: u8,
    /// The part of the image it takes.
    pub area: Clip,
    /// Whether each pixel of `area` goes with it: its own, and what lies enclosed in it, like the
    /// eyes of a slime monster.
    cells: Vec<bool>,
    /// How many of them lie above and left of each corner of a pixel.
    counts: Vec<u32>,
    /// The same pixels as few rectangles of the image.
    pub parts: Vec<Clip>,
    /// Those of them that are of another material, or stay still.
    pub others: Vec<Clip>,
    /// What shows in their place, by kind; a still color is material 0.
    pub under: Vec<(Kind, Vec<Clip>)>,
}
#[cfg(test)]
thread_local! {
    /// How often a piece was looked for.
    pub static FOUND: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
impl Piece {
    /// The piece at a point of the image, or beside it.
    pub fn at(canvas: &Canvas, (x, y): Point) -> Option<Self> {
        #[cfg(test)] FOUND.set(FOUND.get() + 1);
        let materials = canvas.materials()?;
        let (w, h) = canvas.dimensions();
        let near = |r: i32| (-r..=r).flat_map(move |dy| (-r..=r).map(move |dx| (dx, dy)));
        let (x, y) = near(NEAR).map(|(dx, dy)| (dx * dx + dy * dy, x + dx, y + dy))
            .filter(|&(_, x, y)| x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h && materials[y as usize * w + x as usize] != 0)
            .min().map(|(_, x, y)| (x as usize, y as usize))?;
        let material = materials[y * w + x];

        // The pixels that touch, corners too.
        let mut mine = vec![false; w * h];
        mine[y * w + x] = true;
        let (mut open, mut left, mut top, mut right, mut foot) = (vec![(x, y)], x, y, x, y);
        while let Some((x, y)) = open.pop() {
            (left, top, right, foot) = (left.min(x), top.min(y), right.max(x), foot.max(y));
            for ny in y.saturating_sub(1)..(y + 2).min(h) {
                for nx in x.saturating_sub(1)..(x + 2).min(w) {
                    let i = ny * w + nx;
                    if materials[i] == material && !mine[i] { mine[i] = true; open.push((nx, ny)); }
                }
            }
        }
        let (aw, ah) = (right - left + 1, foot - top + 1);
        let area = Clip::new(left as i32, top as i32, aw as i32, ah as i32);
        let mut cells: Vec<bool> = (top..=foot).flat_map(|y| mine[y * w + left..=y * w + right].iter().copied()).collect();
        enclose(&mut cells, aw, ah);

        let mut counts = vec![0; (aw + 1) * (ah + 1)];
        for y in 0..ah {
            let mut row = 0;
            for x in 0..aw {
                row += u32::from(cells[y * aw + x]);
                counts[(y + 1) * (aw + 1) + x + 1] = counts[y * (aw + 1) + x + 1] + row;
            }
        }
        let rows = |of: &dyn Fn(usize) -> Option<Kind>| {
            let mut runs = Vec::new();
            for y in 0..ah {
                let mut x = 0;
                while x < aw {
                    let (start, kind) = (x, of(y * aw + x));
                    while x < aw && of(y * aw + x) == kind { x += 1; }
                    if let Some((material, color, anchor)) = kind { runs.push(super::canvas::Run { x: left + start, y: top + y, width: x - start, color, material, anchor }); }
                }
            }
            living::parts(runs)
        };
        let parts = rows(&|i| cells[i].then_some((0, [0; 3], (0, 0)))).into_iter().flat_map(|(_, parts)| parts).collect();
        let others = rows(&|i| (cells[i] && materials[(top + i / aw) * w + left + i % aw] != material).then_some((0, [0; 3], (0, 0)))).into_iter().flat_map(|(_, parts)| parts).collect();
        let round = surroundings(canvas, area, &cells);
        let under = rows(&|i| cells[i].then(|| round[i]));
        Some(Self { material, area, cells, counts, parts, others, under })
    }
    /// How many of its pixels lie in a part of the image.
    pub fn count(&self, r: Clip) -> u32 {
        let (w, h) = (self.area.w, self.area.h);
        let (x0, y0) = ((r.x - self.area.x).clamp(0, w), (r.y - self.area.y).clamp(0, h));
        let (x1, y1) = ((r.x + r.w - self.area.x).clamp(x0, w), (r.y + r.h - self.area.y).clamp(y0, h));
        let at = |x: i32, y: i32| self.counts[(y * (w + 1) + x) as usize];
        at(x1, y1) + at(x0, y0) - at(x1, y0) - at(x0, y1)
    }
    /// Whether nothing changed between two images that could change it: neither its pixels, nor what
    /// touches it, nor the colors round it.
    pub fn same_on(&self, old: &Canvas, new: &Canvas) -> bool {
        let (far, (w, h)) = (i32::from(ROUND.end), old.dimensions());
        let span = |from: i32, size: i32, room: usize| (from - far).max(0) as usize..((from + size + far) as usize).min(room);
        old.same_within(new, span(self.area.x, self.area.w, w), span(self.area.y, self.area.h, h))
    }
    /// One of its pixels that is still of its material on `canvas`.
    pub fn left_on(&self, canvas: &Canvas) -> Option<Point> {
        let (materials, (w, h)) = (canvas.materials()?, canvas.dimensions());
        self.parts.iter().map(|r| (r.x + r.w / 2, r.y + r.h / 2))
            .find(|&(x, y)| (x as usize) < w && (y as usize) < h && materials[y as usize * w + x as usize] == self.material)
    }
    /// Its pixels, however many are not of its material.
    pub fn size(&self) -> u32 { self.counts.last().copied().unwrap_or(0) }
}

/// Add what lies enclosed in a piece, unless it is large beside the piece: a frame of slime does not
/// take the picture in it along.
fn enclose(cells: &mut [bool], w: usize, h: usize) {
    let most = (cells.iter().filter(|c| **c).count() / 3).max(64);
    let mut seen = cells.to_vec();
    let mut open = Vec::new();
    let mut flood = |seen: &mut Vec<bool>, start: usize| {
        let (mut found, mut edge) = (Vec::new(), false);
        if std::mem::replace(&mut seen[start], true) { return None; }
        open.push(start);
        while let Some(i) = open.pop() {
            found.push(i);
            let (x, y) = (i % w, i / w);
            edge |= x == 0 || y == 0 || x + 1 == w || y + 1 == h;
            let beside = [(x > 0).then(|| i - 1), (x + 1 < w).then_some(i + 1), (y > 0).then(|| i - w), (y + 1 < h).then_some(i + w)];
            for i in beside.into_iter().flatten() { if !std::mem::replace(&mut seen[i], true) { open.push(i); } }
        }
        (!edge && found.len() <= most).then_some(found)
    };
    for start in 0..w * h {
        for i in flood(&mut seen, start).into_iter().flatten() { cells[i] = true; }
    }
}

/// What lies round a piece, for each pixel of its area: the nearest of the colors common there.
fn surroundings(canvas: &Canvas, area: Clip, cells: &[bool]) -> Vec<Kind> {
    let (cw, ch) = canvas.dimensions();
    let far = i32::from(ROUND.end);
    let (x0, y0) = ((area.x - far).max(0), (area.y - far).max(0));
    let (x1, y1) = ((area.x + area.w + far).min(cw as i32), (area.y + area.h + far).min(ch as i32));
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let inside = |i: usize| {
        let (x, y) = ((i % w) as i32 + x0 - area.x, (i / w) as i32 + y0 - area.y);
        x >= 0 && y >= 0 && x < area.w && y < area.h && cells[(y * area.w + x) as usize]
    };
    let kind = |i: usize| -> Kind {
        let at = (y0 as usize + i / w) * cw + x0 as usize + i % w;
        let p = &canvas.pixels()[at * 3..at * 3 + 3];
        let (material, anchor) = canvas.cell(at);
        (material, [p[0], p[1], p[2]], anchor)
    };
    // Go out from `from`, a step at a time, and call `at` with each new pixel and the one it was reached from.
    let spread = |from: Vec<usize>, at: &mut dyn FnMut(usize, usize, u16) -> bool| {
        let (mut now, mut step) = (from, 0);
        while !now.is_empty() {
            step += 1;
            let mut next = Vec::new();
            for i in now {
                let (x, y) = (i % w, i / w);
                let beside = [(x > 0).then(|| i - 1), (x + 1 < w).then_some(i + 1), (y > 0).then(|| i - w), (y + 1 < h).then_some(i + w)];
                for n in beside.into_iter().flatten() { if at(n, i, step) { next.push(n); } }
            }
            now = next;
        }
    };
    let all: Vec<bool> = (0..w * h).map(inside).collect();
    let mut away: Vec<u16> = all.iter().map(|&inside| if inside { 0 } else { u16::MAX }).collect();
    spread((0..w * h).filter(|&i| all[i]).collect(), &mut |n, _, step| {
        let new = away[n] == u16::MAX && step < ROUND.end;
        if new { away[n] = step; }
        new
    });
    // The colors common in the ring, or in the one inside it where the image ends before.
    let common = |ring: std::ops::Range<u16>| {
        let mut counts: BTreeMap<Kind, usize> = BTreeMap::new();
        let mut last: Option<(Kind, usize)> = None;
        for i in (0..w * h).filter(|&i| ring.contains(&away[i])) {
            let kind = kind(i);
            last = match last { Some((k, n)) if k == kind => Some((k, n + 1)), Some((k, n)) => { *counts.entry(k).or_default() += n; Some((kind, 1)) } None => Some((kind, 1)) };
        }
        if let Some((k, n)) = last { *counts.entry(k).or_default() += n; }
        let total: usize = counts.values().sum();
        let many: usize = counts.values().filter(|n| **n * COMMON >= total).sum();
        if many * 2 > total { counts.retain(|_, n| *n * COMMON >= total); }
        counts
    };
    let mut colors = common(ROUND);
    if colors.is_empty() { colors = common(1..ROUND.start); }
    let white: Kind = (0, [255; 3], (0, 0));
    let mut found: Vec<Option<Kind>> = (0..w * h).map(|i| (!all[i] && away[i] != u16::MAX).then(|| kind(i)).filter(|k| colors.contains_key(k))).collect();
    spread((0..w * h).filter(|&i| found[i].is_some()).collect(), &mut |n, i, _| {
        let new = found[n].is_none();
        if new { found[n] = found[i]; }
        new
    });
    let (dx, dy) = ((area.x - x0) as usize, (area.y - y0) as usize);
    (0..cells.len()).map(|i| {
        let (x, y) = (i % area.w as usize, i / area.w as usize);
        found[(y + dy) * w + x + dx].unwrap_or(white)
    }).collect()
}
