//! A pen that draws strokes along paths, and the coverage of a pixel grid by them.
//!
//! Units are pixels of the size being drawn. x goes right from the cell's left edge, and y
//! up from the baseline. Only `+ - * /` and `sqrt` are used, which IEEE 754 defines to the
//! last bit, so every machine draws the same bytes.

type Point = (f64, f64);

/// How far a quarter curve's control points go toward its corner. 0.55 is an ellipse; more
/// is squarer, which opens the counters of a narrow letter.
const ROUND: f64 = 0.62;
/// Straight pieces for each curve.
const PIECES: usize = 20;
/// Samples for each pixel, along x and along y.
const SAMPLES: usize = 16;

#[derive(Clone)]
pub struct Path(Vec<Point>);

/// Start a path at a point.
pub fn at(x: f64, y: f64) -> Path {
    Path(vec![(x, y)])
}

impl Path {
    fn end(&self) -> Point {
        self.0[self.0.len() - 1]
    }

    /// A straight line.
    pub fn l(mut self, x: f64, y: f64) -> Self {
        self.0.push((x, y));
        self
    }

    /// A cubic Bézier curve.
    pub fn c(mut self, a: Point, b: Point, to: Point) -> Self {
        let from = self.end();
        for i in 1..=PIECES {
            let t = i as f64 / PIECES as f64;
            let u = 1.0 - t;
            let mix = |p: f64, q: f64, r: f64, s: f64| {
                u * u * u * p + 3.0 * u * u * t * q + 3.0 * u * t * t * r + t * t * t * s
            };
            self.0.push((mix(from.0, a.0, b.0, to.0), mix(from.1, a.1, b.1, to.1)));
        }
        self
    }

    /// A quarter curve that leaves horizontally and arrives vertically.
    pub fn hv(self, x: f64, y: f64) -> Self {
        let (x0, y0) = self.end();
        self.c((x0 + ROUND * (x - x0), y0), (x, y - ROUND * (y - y0)), (x, y))
    }

    /// A quarter curve that leaves vertically and arrives horizontally.
    pub fn vh(self, x: f64, y: f64) -> Self {
        let (x0, y0) = self.end();
        self.c((x0, y0 + ROUND * (y - y0)), (x - ROUND * (x - x0), y), (x, y))
    }
}

/// The pen's nib: an ellipse `v` wide and `h` high, so a vertical stroke is `v` wide and a
/// horizontal one `h` high. The ends of a stroke are cut square.
#[derive(Clone, Copy)]
pub struct Nib {
    pub v: f64,
    pub h: f64,
}

impl Nib {
    pub fn scaled(self, by: f64) -> Self {
        Self { v: self.v * by, h: self.h * by }
    }

    /// This nib, but at least `least` wide and high.
    pub fn at_least(self, least: f64) -> Self {
        Self { v: self.v.max(least), h: self.h.max(least) }
    }

    /// Half the width, along x, of a straight stroke that goes `dx` across and `dy` up.
    pub fn half_width(self, dx: f64, dy: f64) -> f64 {
        let flat = dx * self.h / self.v;
        self.v / 2.0 * (flat * flat + dy * dy).sqrt() / dy.abs()
    }
}

enum Shape {
    Stroke { path: Vec<Point>, nib: Nib },
    /// Straight sides, in either direction around.
    Polygon(Vec<Point>),
}

impl Shape {
    fn has(&self, x: f64, y: f64) -> bool {
        match self {
            Self::Stroke { path, nib } => {
                // Where x is scaled, the nib is a circle.
                let k = nib.h / nib.v;
                let (px, reach) = (x * k, nib.h * nib.h / 4.0);
                let last = path.len() - 2;
                path.windows(2).enumerate().any(|(i, ends)| {
                    let ((ax, ay), (bx, by)) = (ends[0], ends[1]);
                    let (ax, bx) = (ax * k, bx * k);
                    let (dx, dy) = (bx - ax, by - ay);
                    let along = (px - ax) * dx + (y - ay) * dy;
                    let length = dx * dx + dy * dy;
                    // Inside the path a joint is round. Its two ends are square.
                    let near = if along < 0.0 {
                        if i == 0 { return false }
                        (px - ax) * (px - ax) + (y - ay) * (y - ay)
                    } else if along > length {
                        if i == last { return false }
                        (px - bx) * (px - bx) + (y - by) * (y - by)
                    } else if length == 0.0 {
                        return false;
                    } else {
                        let across = (px - ax) * dy - (y - ay) * dx;
                        across * across / length
                    };
                    near <= reach
                })
            }
            Self::Polygon(points) => {
                let mut inside = false;
                let mut before = points[points.len() - 1];
                for &(bx, by) in points {
                    let (ax, ay) = before;
                    if (ay > y) != (by > y) && x < ax + (y - ay) * (bx - ax) / (by - ay) {
                        inside = !inside;
                    }
                    before = (bx, by);
                }
                inside
            }
        }
    }
}

type Box4 = [f64; 4];

/// What has been drawn: shapes that add ink or take it away, in order.
#[derive(Default)]
pub struct Drawing {
    shapes: Vec<(Shape, Option<Box4>, bool)>,
}

impl Drawing {
    pub fn stroke(&mut self, path: Path, nib: Nib) {
        self.shapes.push((Shape::Stroke { path: path.0, nib }, None, true));
    }

    /// A stroke, and only what of it is in the box from (`x0`, `y0`) to (`x1`, `y1`).
    pub fn stroke_in(&mut self, path: Path, nib: Nib, within: Box4) {
        self.shapes.push((Shape::Stroke { path: path.0, nib }, Some(within), true));
    }

    pub fn polygon(&mut self, points: Vec<Point>) {
        self.shapes.push((Shape::Polygon(points), None, true));
    }

    /// What a closed path is around.
    pub fn fill(&mut self, path: Path) {
        self.polygon(path.0);
    }

    pub fn rect(&mut self, x0: f64, y0: f64, x1: f64, y1: f64) {
        self.polygon(vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]);
    }

    /// Add what is in `other`, made `by` times as large and then moved. A negative number
    /// turns it around.
    pub fn place(&mut self, other: Drawing, by: Point, to: Point) {
        let put = |(x, y): Point| (x * by.0 + to.0, y * by.1 + to.1);
        for (shape, within, adds) in other.shapes {
            let shape = match shape {
                Shape::Stroke { path, nib } => Shape::Stroke {
                    path: path.into_iter().map(put).collect(),
                    nib: Nib { v: nib.v * by.0.abs(), h: nib.h * by.1.abs() },
                },
                Shape::Polygon(points) => Shape::Polygon(points.into_iter().map(put).collect()),
            };
            let within = within.map(|[x0, y0, x1, y1]| {
                let ((ax, ay), (bx, by)) = (put((x0, y0)), put((x1, y1)));
                [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)]
            });
            self.shapes.push((shape, within, adds));
        }
    }

    /// Take ink away in a polygon.
    pub fn cut(&mut self, points: Vec<Point>) {
        self.shapes.push((Shape::Polygon(points), None, false));
    }

    fn ink(&self, x: f64, y: f64) -> bool {
        self.shapes.iter().fold(false, |ink, (shape, within, adds)| {
            // Only a shape that would change the answer is asked.
            let here = ink != *adds
                && within.map_or(true, |[x0, y0, x1, y1]| x >= x0 && x <= x1 && y >= y0 && y <= y1)
                && shape.has(x, y);
            if here { *adds } else { ink }
        })
    }

    /// The part of each pixel that is ink, 0 to 255, in rows from the top.
    pub fn coverage(&self, width: usize, height: usize, baseline: usize) -> Vec<u8> {
        let step = 1.0 / SAMPLES as f64;
        let place = |pixel: usize, sample: usize| pixel as f64 + (sample as f64 + 0.5) * step;
        let all = SAMPLES * SAMPLES;
        let mut out = Vec::with_capacity(width * height);
        for row in 0..height {
            for column in 0..width {
                let inked = (0..all)
                    .filter(|n| {
                        let y = baseline as f64 - place(row, n / SAMPLES);
                        self.ink(place(column, n % SAMPLES), y)
                    })
                    .count();
                out.push(((inked * 255 + all / 2) / all) as u8);
            }
        }
        out
    }
}
