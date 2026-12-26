//! The pixels of lines and shapes, as rows. It is integer geometry, so that every machine in a
//! session paints the same ones, in whatever order.
//!
//! A line `width` pixels wide takes each pixel whose middle is at most half of that from its path.
//! So it is as thick at one angle as at another, its ends and its joints are round, and a shape's
//! outline grows evenly to both sides. Lengths are doubled here, so that half a width is a whole
//! number; the path of an even width lies half a pixel right of its points and below them, or it
//! would be a pixel wider than it says. A line one pixel wide is a plain digital one.
//!
//! What is filled is all that the outline goes round, however often: a star whose sides cross has
//! no hole.
use super::{textures::{edge, Paint}, Point};
use super::alloc::{vec, vec::Vec};
use core::ops::Range;

/// The line, the rectangle, the circle, and the polygon, by their places in `super::NAMES`.
pub const LINE: usize = 2;
pub const RECTANGLE: usize = 3;
pub const CIRCLE: usize = 4;
pub const POLYGON: usize = 9;

/// Some neighboring pixels: their row, and their columns.
pub type Row = (i32, Range<i32>);
/// The columns and the rows of what is painted on; nothing outside them is computed.
pub type Within = (Range<i32>, Range<i32>);

/// How a shape is painted. The number is the one that a session sends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style { #[default] Outline, Filled, Both }
impl Style {
    pub const ALL: [Self; 3] = [Self::Outline, Self::Filled, Self::Both];
    pub fn of(number: u8) -> Self { Self::ALL.get(usize::from(number)).copied().unwrap_or_default() }
}

/// A line, or a shape between its two points or its corners.
#[derive(Clone, Copy, Debug)]
pub struct Shape<'a> {
    pub tool: usize,
    pub width: i32,
    pub style: Style,
    pub points: &'a [Point],
    /// Whether it is a polygon that is still being drawn, whose last corner does not join the first.
    pub open: bool,
}
/// Where a pen goes: from point to point, or round a middle.
pub enum Path { Through(Vec<Point>), Round(Point, i64) }

impl<'a> Shape<'a> {
    /// A whole one.
    pub fn new(tool: usize, style: Style, width: i32, points: &'a [Point]) -> Self { Self { tool, width, style, points, open: false } }
    /// What it paints, one over the other: each paint, and the rows that `Paint::fill` colors.
    pub fn layers(&self, paint: Paint, within: &Within) -> Vec<(Paint, Vec<Row>)> {
        let (Some(&first), Some(&last)) = (self.points.first(), self.points.last()) else { return Vec::new() };
        let path = match self.tool {
            CIRCLE => Path::Round(first, distance(first, last)),
            _ if self.open && self.style == Style::Outline => Path::Through(self.points.to_vec()),
            _ => Path::of(self.tool, self.points),
        };
        let style = if self.tool == LINE { Style::Outline } else { self.style };
        let line = |paint| path.rows(self.width, paint, within);
        match style {
            Style::Outline => vec![(paint, line(paint))],
            Style::Filled => vec![(paint, path.inside(within))],
            Style::Both => { let edge = Paint::plain(edge(paint)); vec![(paint, path.inside_of(self.width, within)), (edge, line(edge))] }
        }
    }
}
/// How far from its path a line paints.
pub fn reach(width: i32, paint: Paint) -> i32 { paint.reach(width) / 2 }
/// What a pen paints that goes through the points.
pub fn stroke(points: &[Point], width: i32, paint: Paint, within: &Within) -> Vec<Row> {
    Path::Through(points.to_vec()).rows(width, paint, within)
}

/// The sine of each 128th of a circle's first quarter, of 16384.
const SINE: [i32; 33] = [0, 804, 1606, 2404, 3196, 3981, 4756, 5520, 6270, 7005, 7723, 8423, 9102, 9760, 10394, 11003, 11585, 12140, 12665, 13160, 13623, 14053, 14449, 14811, 15137, 15426, 15679, 15893, 16069, 16207, 16305, 16364, 16384];

impl Path {
    /// The outline of a line, a rectangle, or a polygon.
    pub fn of(tool: usize, points: &[Point]) -> Self {
        let (Some(&first), Some(&last)) = (points.first(), points.last()) else { return Path::Through(Vec::new()) };
        Path::Through(match tool {
            LINE => vec![first, last],
            RECTANGLE => vec![first, (last.0, first.1), last, (first.0, last.1), first],
            _ => points.iter().chain([&first]).copied().collect(),
        })
    }
    /// The outline of an oval that fills a box `w` by `h` with its corner at `(x, y)`. A circle with a pixel as its
    /// middle is the one that the tool draws.
    pub fn oval((x, y): Point, (w, h): Point) -> Self {
        if w == h && w % 2 == 1 { return Path::Round((x + w / 2, y + h / 2), (w / 2).into()); }
        let sine = |i: usize| match i / 32 % 4 { 0 => SINE[i % 32], 1 => SINE[32 - i % 32], 2 => -SINE[i % 32], _ => -SINE[32 - i % 32] };
        let on = |from: i32, size: i32, sine: i32| from + ((i64::from(size - 1) * i64::from(16384 + sine) + 16384) / 32768) as i32;
        Path::Through((0..=128).map(|i| (on(x, w, sine(i + 32)), on(y, h, sine(i)))).collect())
    }
    fn segments(points: &[Point]) -> impl Iterator<Item = (Point, Point)> + '_ {
        let dot = (points.len() == 1).then(|| (points[0], points[0]));
        dot.into_iter().chain(points.windows(2).map(|p| (p[0], p[1])))
    }
    /// The rows of every pixel at most `reach` from it, doubled, for a line of that width.
    fn near(&self, width: i32, reach: i32, within: &Within) -> Vec<Row> {
        let mut rows = Vec::new();
        match self {
            Path::Through(points) => for (a, b) in Self::segments(points).filter(|part| near_to(*part, reach / 2 + 2, within)) { capsule(doubled(a, width), doubled(b, width), reach.into(), within, &mut rows); },
            Path::Round(middle, r) => ring(doubled(*middle, width), 2 * r, reach.into(), within, &mut rows),
        }
        rows
    }
    /// The one pixel wide line.
    fn thin(&self, within: &Within) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut put = |x: i64, y: i64| rows.extend(row(y, x, x, within));
        match self {
            Path::Through(points) => for (a, b) in Self::segments(points).filter(|part| near_to(*part, 1, within)) { trace(a, b, &mut put); },
            Path::Round(middle, r) => round(*middle, *r, &mut put),
        }
        rows
    }
    /// What a line of that width along it paints.
    pub fn rows(&self, width: i32, paint: Paint, within: &Within) -> Vec<Row> {
        if paint.thins() { return self.sprayed(width, paint, within); }
        let rows = joined(if width <= 1 { self.thin(within) } else { self.near(width, width, within) });
        if !paint.leaves_specks() { return rows; }
        let mut kept = Vec::new();
        for (y, columns) in rows {
            let mut from = columns.start;
            for x in columns.clone().filter(|&x| paint.leaves(x, y)).chain([columns.end]) {
                if x > from { kept.push((y, from..x)); }
                from = x + 1;
            }
        }
        kept
    }
    /// The rows of a paint that thins out toward the edge: a pixel shows by its distance alone.
    fn sprayed(&self, width: i32, paint: Paint, within: &Within) -> Vec<Row> {
        let reach = paint.reach(width);
        // Only the part that it reaches, for each segment of a stroke comes alone and the canvas is large.
        let near = self.near(width, reach, within);
        let (Some(first), Some(last)) = (near.iter().map(|r| r.0).min(), near.iter().map(|r| r.0).max()) else { return Vec::new() };
        let (left, right) = near.iter().fold((i32::MAX, i32::MIN), |(left, right), (_, x)| (left.min(x.start), right.max(x.end)));
        let (columns, rows) = &(left..right, first..last + 1);
        let across = columns.len();
        let mut shows = vec![false; across * rows.len()];
        let mut spray = |near: Vec<Row>, far: &dyn Fn(i32, i32) -> i64| for (y, part) in near {
            let line = &mut shows[(y - rows.start) as usize * across..][..across];
            for x in part {
                let shown = &mut line[(x - columns.start) as usize];
                *shown = *shown || paint.shows(x, y, far(x, y), width);
            }
        };
        match self {
            Path::Through(points) => for (a, b) in Self::segments(points) {
                let near = Path::Through(vec![a, b]).near(width, reach, &(columns.clone(), rows.clone()));
                let (a, b) = (doubled(a, width), doubled(b, width));
                spray(near, &|x, y| away(a, b, (2 * i64::from(x), 2 * i64::from(y))));
            },
            Path::Round(middle, r) => {
                let (cx, cy) = doubled(*middle, width);
                // The distance from the circle, in sixteenths until it is squared.
                let far = |x: i32, y: i32| (floor_sqrt(((2 * i64::from(x) - cx).pow(2) + (2 * i64::from(y) - cy).pow(2)) * 256) - 32 * r).pow(2) / 256;
                spray(near, &far);
            }
        }
        let mut all = Vec::new();
        for (y, line) in rows.clone().zip(shows.chunks_exact(across)) {
            let mut x = 0;
            while let Some(skip) = line[x..].iter().position(|&s| s) {
                let start = x + skip;
                x = start + line[start..].iter().position(|&s| !s).unwrap_or(across - start);
                all.push((y, columns.start + start as i32..columns.start + x as i32));
            }
        }
        all
    }
    /// The rows inside it, its one pixel wide line with them.
    pub fn inside(&self, within: &Within) -> Vec<Row> { self.area(self.thin(within), true, within) }
    /// The rows inside it that a line of that width goes round. A wider one covers all of the thin one that is inside.
    pub fn inside_of(&self, width: i32, within: &Within) -> Vec<Row> { if width > 1 { self.area(Vec::new(), false, within) } else { self.inside(within) } }
    fn area(&self, mut rows: Vec<Row>, all: bool, within: &Within) -> Vec<Row> {
        match self {
            Path::Through(points) => {
                let mut crossings = Vec::new();
                for y in within.1.clone() {
                    crossings.clear();
                    for (a, b) in Self::segments(points) {
                        let (low, high, way) = if a.1 < b.1 { (a, b, 1) } else { (b, a, -1) };
                        if y < low.1 || y >= high.1 { continue; }
                        // Where the side crosses the row, a fraction.
                        let of = i64::from(high.1 - low.1);
                        crossings.push((i64::from(low.0) * of + i64::from(y - low.1) * i64::from(high.0 - low.0), of, way));
                    }
                    // The sides of a shape can be millions of pixels long.
                    crossings.sort_unstable_by(|a, b| (i128::from(a.0) * i128::from(b.1)).cmp(&(i128::from(b.0) * i128::from(a.1))));
                    let mut turns = 0;
                    for pair in crossings.windows(2) {
                        turns += pair[0].2;
                        if turns != 0 { rows.extend(row(y.into(), ceil(pair[0].0, pair[0].1), pair[1].0.div_euclid(pair[1].1), within)); }
                    }
                }
            }
            // The edge of the whole disc is the outline that a thin circle draws.
            Path::Round(middle, r) => for y in within.1.clone() {
                let left = r * r + if all { *r } else { 0 } - (i64::from(y) - i64::from(middle.1)).pow(2);
                if left < 0 { continue; }
                let half = floor_sqrt(left);
                rows.extend(row(y.into(), i64::from(middle.0) - half, i64::from(middle.0) + half, within));
            },
        }
        joined(rows)
    }
}

/// Whether a side comes within `reach` of what is painted on, by its box.
fn near_to(((ax, ay), (bx, by)): (Point, Point), reach: i32, (columns, rows): &Within) -> bool {
    ax.min(bx) - reach < columns.end && ax.max(bx) + reach >= columns.start && ay.min(by) - reach < rows.end && ay.max(by) + reach >= rows.start
}
/// A point of the path of a line of that width, doubled.
fn doubled((x, y): Point, width: i32) -> (i64, i64) {
    let half = i64::from(width % 2 == 0);
    (2 * i64::from(x) + half, 2 * i64::from(y) + half)
}
/// The part of a row between two columns, both with it, that lies within.
fn row(y: i64, from: i64, to: i64, (columns, rows): &Within) -> Option<Row> {
    let (from, to) = (from.max(columns.start.into()), to.min(i64::from(columns.end) - 1));
    (y >= rows.start.into() && y < rows.end.into() && from <= to).then(|| (y as i32, from as i32..to as i32 + 1))
}
/// Rows in order, those that overlap or touch as one.
pub fn joined(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_unstable_by_key(|(y, x)| (*y, x.start));
    rows.dedup_by(|next, row| {
        let joins = next.0 == row.0 && next.1.start <= row.1.end;
        if joins { row.1.end = row.1.end.max(next.1.end); }
        joins
    });
    rows
}
fn ceil(a: i64, b: i64) -> i64 { -(-a).div_euclid(b) }
/// The whole numbers `n` for which `by * n` is from `low` to `high`; `None` for all or for none of them.
fn between(by: i64, low: i64, high: i64) -> Result<(i64, i64), bool> {
    match by {
        0 => Err(low <= 0 && high >= 0),
        1.. => Ok((ceil(low, by), high.div_euclid(by))),
        _ => Ok((ceil(-high, -by), (-low).div_euclid(-by))),
    }
}
/// The rows of all pixels at most `reach` from the line between two points. All of it is doubled.
fn capsule(a: (i64, i64), b: (i64, i64), reach: i64, within: &Within, rows: &mut Vec<Row>) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let side = (reach * reach).checked_mul(length).map_or_else(|| (i128::from(reach * reach) * i128::from(length)).isqrt() as i64, floor_sqrt);
    let from = ceil(a.1.min(b.1) - reach, 2).max(within.1.start.into());
    let to = (a.1.max(b.1) + reach).div_euclid(2).min(i64::from(within.1.end) - 1);
    for y in from..=to {
        // It is a convex shape, so the row is all that lies between its parts there.
        let (mut low, mut high) = (i64::MAX, i64::MIN);
        for end in [a, b] {
            let left = reach * reach - (2 * y - end.1).pow(2);
            if left < 0 { continue; }
            let half = floor_sqrt(left);
            (low, high) = (low.min(end.0 - half), high.max(end.0 + half));
        }
        // Beside the line: near enough to it, and past neither end.
        let down = 2 * y - a.1;
        let (near, along) = (between(dy, dx * down - side, dx * down + side), between(dx, -dy * down, length - dy * down));
        let part = match (near, along) {
            (Ok(a), Ok(b)) => Some((a.0.max(b.0), a.1.min(b.1))),
            (Ok(part), Err(true)) | (Err(true), Ok(part)) => Some(part),
            _ => None,
        };
        if let Some((from, to)) = part.filter(|(from, to)| from <= to) { (low, high) = (low.min(a.0 + from), high.max(a.0 + to)); }
        if low <= high { rows.extend(row(y, ceil(low, 2), high.div_euclid(2), within)); }
    }
}
/// The rows of all pixels at most `reach` from a circle. All of it is doubled.
fn ring((x, y): (i64, i64), r: i64, reach: i64, within: &Within, rows: &mut Vec<Row>) {
    let (outer, inner) = (r + reach, r - reach);
    for at in within.1.clone() {
        let down = (2 * i64::from(at) - y).pow(2);
        if down > outer * outer { continue; }
        let wide = floor_sqrt(outer * outer - down);
        let (from, to) = (ceil(x - wide, 2), (x + wide).div_euclid(2));
        if inner > 0 && down < inner * inner {
            // The hole: what is nearer to the middle.
            let hole = floor_sqrt(inner * inner - down - 1);
            rows.extend(row(at.into(), from, (x - hole - 1).div_euclid(2), within));
            rows.extend(row(at.into(), ceil(x + hole + 1, 2), to, within));
        } else {
            rows.extend(row(at.into(), from, to, within));
        }
    }
}
/// The square of the distance from `p` to the line between two points.
fn away(a: (i64, i64), b: (i64, i64), p: (i64, i64)) -> i64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (x, y) = (p.0 - a.0, p.1 - a.1);
    let (along, length) = (x * dx + y * dy, dx * dx + dy * dy);
    if along <= 0 { x * x + y * y }
    else if along >= length { (p.0 - b.0).pow(2) + (p.1 - b.1).pow(2) }
    else {
        let across = dx * y - dy * x;
        across.checked_pow(2).map_or_else(|| (i128::from(across).pow(2) / i128::from(length)) as i64, |far| far / length)
    }
}
/// A box: its corner and its size.
pub type Box2 = (Point, Point);
/// Where a coordinate of something in one box lies once that is stretched to another, by the first and the length of
/// each side. Two sides of one length keep every distance, and so does what lies beside a box that has no length: half of
/// a thick line does.
pub fn along(p: i32, (from, length): (i32, i32), (to, new): (i32, i32)) -> i32 {
    if length == new { return p - from + to; }
    if length <= 1 || new <= 1 {
        return if p < from { to + p - from } else if p >= from + length { to + new + p - from - length } else { to + new / 2 };
    }
    let (length, new) = (i64::from(length) - 1, i64::from(new) - 1);
    to + (2 * i64::from(p - from) * new + length).div_euclid(2 * length) as i32
}
/// The rows of a stroke that was made in one box and is stretched, its width with it, to another: each pixel whose
/// middle, taken back to the first box, the stroke has there.
pub fn stretched(points: &[Point], width: i32, (from, size): Box2, (to, new): Box2, within: &Within) -> Vec<Row> {
    // Eighths of a pixel of the first box, doubled: there are 16 of them to a pixel.
    let back = |t: i32, (f, length): (i32, i32), (t0, new): (i32, i32)| -> i64 {
        let past = i64::from(t - t0);
        16 * i64::from(f) + if length == new || past < 0 && new <= 1 { 16 * past }
            else if new > 1 { 16 * past * i64::from(length - 1) / i64::from(new - 1) }
            else if past > 0 { 16 * (past + i64::from(length - 1)) } else { 8 * i64::from(length - 1) }
    };
    let (sides, news) = ([(from.0, size.0), (from.1, size.1)], [(to.0, new.0), (to.1, new.1)]);
    let mut rows = Vec::new();
    for (a, b) in Path::segments(points) {
        let reach = |of: fn(Point) -> i32, i: usize, within: &Range<i32>| {
            let (low, high) = (of(a).min(of(b)) - width, of(a).max(of(b)) + width);
            (along(low, sides[i], news[i]) - 1).max(within.start)..(along(high, sides[i], news[i]) + 2).min(within.end)
        };
        let (columns, lines) = (reach(|p| p.0, 0, &within.0), reach(|p| p.1, 1, &within.1));
        let (a, b) = (doubled(a, width), doubled(b, width));
        let (a, b) = ((8 * a.0, 8 * a.1), (8 * b.0, 8 * b.1));
        let most = (8 * i64::from(width)).pow(2);
        for y in lines {
            let down = back(y, sides[1], news[1]);
            let mut shown = columns.clone().filter(|&x| away(a, b, (back(x, sides[0], news[0]), down)) <= most);
            // The part of a row near a line has no gap.
            if let Some(first) = shown.next() { rows.push((y, first..shown.last().unwrap_or(first) + 1)); }
        }
    }
    joined(rows)
}
/// Bresenham's line.
fn trace(a: Point, b: Point, mut put: impl FnMut(i64, i64)) {
    let (mut x, mut y) = (i64::from(a.0), i64::from(a.1));
    let (x1, y1) = (i64::from(b.0), i64::from(b.1));
    let (dx, dy) = ((x1 - x).abs(), -(y1 - y).abs());
    let (sx, sy) = (if x < x1 { 1 } else { -1 }, if y < y1 { 1 } else { -1 });
    let mut err = dx + dy;
    loop {
        put(x, y);
        if x == x1 && y == y1 { break; }
        let e = 2 * err;
        if e >= dy { err += dy; x += sx; }
        if e <= dx { err += dx; y += sy; }
    }
}
/// The midpoint circle.
fn round(middle: Point, r: i64, mut put: impl FnMut(i64, i64)) {
    let (mut x, mut y, mut err) = (r, 0i64, 1 - r);
    while x >= y {
        for (ox, oy) in [(x, y), (y, x), (-y, x), (-x, y), (-x, -y), (-y, -x), (y, -x), (x, -y)] {
            put(i64::from(middle.0) + ox, i64::from(middle.1) + oy);
        }
        y += 1;
        if err < 0 { err += 2 * y + 1; } else { x -= 1; err += 2 * (y - x) + 1; }
    }
}
/// The whole part of the distance between two points.
pub fn distance(a: Point, b: Point) -> i64 {
    floor_sqrt((i64::from(b.0) - i64::from(a.0)).pow(2) + (i64::from(b.1) - i64::from(a.1)).pow(2))
}
fn floor_sqrt(n: i64) -> i64 { n.isqrt() }

/// Where a drag that keeps a shape regular (Shift) ends: a side at a step of 45 degrees, or a
/// rectangle as wide as it is high.
pub fn regular(tool: usize, from: Point, to: Point) -> Point {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let (across, down) = (dx.abs(), dy.abs());
    let (right, below) = (if dx < 0 { -1 } else { 1 }, if dy < 0 { -1 } else { 1 });
    let square = tool == RECTANGLE;
    // The tangent of 22.5 degrees is a little over two fifths.
    if tool == CIRCLE { return to; }
    if !square && down * 5 < across * 2 { return (to.0, from.1); }
    if !square && across * 5 < down * 2 { return (from.0, to.1); }
    let side = if square { across.max(down) } else { (across + down) / 2 };
    (from.0 + right * side, from.1 + below * side)
}
