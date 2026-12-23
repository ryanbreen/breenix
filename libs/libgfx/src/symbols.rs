//! The Mac's modifier-key symbols (Command, Option, Shift, Control) as our own outlines, for
//! menus' shortcuts. Each symbol is a few strokes in a square, turned into closed polygons
//! wound one way so the nonzero winding rule joins them; `smooth::symbol` fills them as it
//! fills a glyph, at any size. Pure geometry: no device, no allocator beyond `alloc`.

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Symbol {
    Control,
    Option,
    Shift,
    Command,
}

type Point = [f32; 2];

/// The symbol's polygons in a `side`-pixel square, its strokes `weight` pixels wide.
pub fn outline(symbol: Symbol, side: f32, weight: f32) -> Vec<Vec<Point>> {
    // Inset so a stroke's outer edge stays inside the square.
    let inset = weight / 2.0 + side * 0.02;
    let span = side - 2.0 * inset;
    let at = |x: f32, y: f32| [inset + x * span, inset + y * span];
    let mut out = Vec::new();
    match symbol {
        Symbol::Control => stroke(&[at(0.16, 0.62), at(0.5, 0.28), at(0.84, 0.62)], false, weight, &mut out),
        Symbol::Option => {
            stroke(&[at(0.0, 0.24), at(0.34, 0.24), at(0.66, 0.78), at(1.0, 0.78)], false, weight, &mut out);
            stroke(&[at(0.6, 0.24), at(1.0, 0.24)], false, weight, &mut out);
        }
        Symbol::Shift => stroke(
            &[at(0.5, 0.04), at(0.96, 0.5), at(0.71, 0.5), at(0.71, 0.96), at(0.29, 0.96), at(0.29, 0.5), at(0.04, 0.5)],
            true,
            weight,
            &mut out,
        ),
        Symbol::Command => {
            // A square whose sides run on past its corners and curl into four loops: each
            // loop a circle tangent to the two sides it joins, three quarters of it drawn.
            let r = 1.0 / 6.0;
            let (lo, hi) = (2.0 * r, 1.0 - 2.0 * r);
            let mut path = Vec::new();
            let arc = |path: &mut Vec<Point>, cx: f32, cy: f32, from: f32| {
                const STEPS: usize = 18;
                for step in 0..=STEPS {
                    let angle = (from - 270.0 * step as f32 / STEPS as f32).to_radians();
                    path.push(at(cx + r * cos(angle), cy + r * sin(angle)));
                }
            };
            path.push(at(lo - r, lo));
            arc(&mut path, hi + r, lo - r, 90.0);
            arc(&mut path, hi + r, hi + r, 180.0);
            arc(&mut path, lo - r, hi + r, 270.0);
            arc(&mut path, lo - r, lo - r, 0.0);
            path.pop();
            stroke(&path, true, weight, &mut out);
        }
    }
    out
}

/// A stroke `weight` wide along `points`: one quadrilateral per segment and a mitred join
/// at each corner, each wound counter-clockwise (in a y-down raster) so overlaps add.
fn stroke(points: &[Point], closed: bool, weight: f32, out: &mut Vec<Vec<Point>>) {
    let half = weight / 2.0;
    let count = points.len();
    let segments = if closed { count } else { count - 1 };
    let normal = |i: usize| {
        let (a, b) = (points[i % count], points[(i + 1) % count]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = sqrt(dx * dx + dy * dy).max(1e-6);
        [-dy / length * half, dx / length * half]
    };
    for i in 0..segments {
        let (a, b, n) = (points[i], points[(i + 1) % count], normal(i));
        push(out, alloc::vec![add(a, n), add(b, n), sub(b, n), sub(a, n)]);
    }
    let joins = if closed { 0..count } else { 1..count - 1 };
    for i in joins {
        let v = points[i];
        let (n1, n2) = (normal((i + count - 1) % count), normal(i));
        let sum = add(n1, n2);
        let sum_length = sqrt(sum[0] * sum[0] + sum[1] * sum[1]);
        // cos of half the turn: |n1 + n2| / (2 * half). Past a turn of about 140 degrees
        // the mitre would reach too far; a bevel joins it instead.
        let cos_half = sum_length / (2.0 * half);
        for sign in [1.0f32, -1.0] {
            let (a, b) = (scale(n1, sign), scale(n2, sign));
            if cos_half > 0.34 {
                let reach = half / cos_half / sum_length;
                let tip = add(v, scale(sum, sign * reach));
                push(out, alloc::vec![v, add(v, a), tip, add(v, b)]);
            } else {
                push(out, alloc::vec![v, add(v, a), add(v, b)]);
            }
        }
    }
}

fn push(out: &mut Vec<Vec<Point>>, mut polygon: Vec<Point>) {
    let mut area = 0.0;
    for (i, a) in polygon.iter().enumerate() {
        let b = polygon[(i + 1) % polygon.len()];
        area += a[0] * b[1] - b[0] * a[1];
    }
    if area.abs() < 1e-6 {
        return;
    }
    if area < 0.0 {
        polygon.reverse();
    }
    out.push(polygon);
}

fn add(a: Point, b: Point) -> Point { [a[0] + b[0], a[1] + b[1]] }
fn sub(a: Point, b: Point) -> Point { [a[0] - b[0], a[1] - b[1]] }
fn scale(a: Point, k: f32) -> Point { [a[0] * k, a[1] * k] }

// core has no f32 sqrt, sin, or cos without std; these are close enough for outlines.
pub fn sqrt(v: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let mut x = if v > 1.0 { v } else { 1.0 };
    for _ in 0..20 {
        x = 0.5 * (x + v / x);
    }
    x
}
fn sin(angle: f32) -> f32 {
    // Reduce to [-pi, pi], then a Taylor series to the 11th power: under 1e-6 there.
    let tau = core::f32::consts::TAU;
    let mut a = angle % tau;
    if a > core::f32::consts::PI { a -= tau; }
    if a < -core::f32::consts::PI { a += tau; }
    let a2 = a * a;
    a * (1.0 - a2 / 6.0 * (1.0 - a2 / 20.0 * (1.0 - a2 / 42.0 * (1.0 - a2 / 72.0 * (1.0 - a2 / 110.0)))))
}
fn cos(angle: f32) -> f32 { sin(angle + core::f32::consts::FRAC_PI_2) }
