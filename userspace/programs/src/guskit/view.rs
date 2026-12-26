//! Which part of the endless drawing the window shows, and how large.
//!
//! The view is this user's alone: it is no part of the drawing, of its undo, or of what is saved. It shows the drawing by
//! texels (`scene::tiles`): one is a pixel of the drawing, or from far off a square of 2 to the power of `level` of them.
//! `BLOCK` texels fill `n` device pixels, a whole number, and the view moves by whole device pixels. So each texel keeps
//! the device pixels it has while the view moves, and nothing shimmers.
use super::{canvas::Point, scene::tiles::{LEVELS, PIECES, SIDE}, Clip};
use libcollab::wire::{self, Area};
use std::time::{Duration, Instant};

pub const BLOCK: i32 = 64;
/// The smallest and the largest zoom, and those that a key or a button goes on to, in percent of true size.
const LEAST: f64 = 5.0;
const MOST: f64 = 1600.0;
const STOPS: [i32; 16] = [5, 10, 17, 25, 33, 50, 67, 100, 150, 200, 300, 400, 600, 800, 1200, 1600];
/// How far from the middle of the drawing the view goes, in its pixels. At true size a wheel turned without a stop takes
/// hours to get there, and a file, a message, and what is drawn there have as much room again.
pub const FARTHEST: i32 = wire::FAR / 2;
/// How far a step of the wheel goes, in logical units, and by how much it zooms.
const STEP: f64 = 40.0;
const ZOOM: f64 = 1.12;
/// The time in which half of the way that is left is gone.
const HALF: f64 = 0.028;
/// The first of an edge's pixels, in logical units, where a hand that draws moves the view on, and how fast that goes
/// at the edge itself, in logical units a second.
const EDGE: i32 = 22;
const FAST: f64 = 900.0;

/// What a view goes on to.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Goal {
    /// So many device pixels on.
    By(f64, f64),
    /// To a zoom, with a place of the drawing kept under one of the window.
    Zoom { to: f64, under: (f64, f64), at: (f64, f64) },
}

#[derive(Clone, Copy, Debug)]
pub struct View {
    /// The part of the window that shows the drawing, in device pixels.
    pub window: Clip,
    /// The device pixels of a logical unit, and so of a pixel of the drawing at true size.
    pub scale: i32,
    /// The place of the drawing at the window's upper left corner.
    corner: (f64, f64),
    n: i32,
    level: u8,
    /// The same corner in device pixels, counted from the drawing's middle.
    at: (i64, i64),
    goal: Option<Goal>,
    stepped: Option<Instant>,
}
/// What makes two views show the same.
pub type Look = (Clip, i32, u8, (i64, i64));

impl View {
    /// True size, with the middle of the drawing in the middle of the window.
    pub fn new(window: Clip, scale: i32) -> Self {
        let mut view = Self { window, scale: scale.max(1), corner: (0.0, 0.0), n: 0, level: 0, at: (0, 0), goal: None, stepped: None };
        view.home();
        view
    }
    pub fn home(&mut self) { self.show((0, 0), 100.0); }
    pub fn look(&self) -> Look { (self.window, self.n, self.level, self.at) }
    pub fn level(&self) -> u8 { self.level }
    /// How many device pixels `BLOCK` texels fill.
    pub fn n(&self) -> i32 { self.n }
    /// True size, with a place of the drawing at the window's upper left corner.
    pub fn start_at(&mut self, corner: Point) {
        self.show(corner, 100.0);
        self.corner = (corner.0.into(), corner.1.into());
        self.fix();
    }
    /// Another part of the window: the drawing stays where it is in that.
    pub fn set_window(&mut self, window: Clip) {
        let (size, old) = (self.size(), std::mem::replace(&mut self.window, window));
        self.corner = (self.corner.0 + f64::from(window.x - old.x) / size, self.corner.1 + f64::from(window.y - old.y) / size);
        self.fix();
    }

    /// Device pixels for each pixel of the drawing.
    fn size(&self) -> f64 { f64::from(self.n) / f64::from(BLOCK << self.level) }
    fn exact(&self) -> f64 { self.size() / f64::from(self.scale) * 100.0 }
    pub fn percent(&self) -> i32 { (self.exact().round() as i32).max(1) }
    /// Zoom as near to that as whole numbers let it.
    fn set_size(&mut self, percent: f64) {
        let size = percent.clamp(LEAST, MOST) / 100.0 * f64::from(self.scale);
        self.level = (0..LEVELS).find(|level| size * f64::from(1 << level) > 0.5 + 1e-9).unwrap_or(LEVELS);
        self.n = (size * f64::from(BLOCK << self.level)).round().max(f64::from(BLOCK / 2)) as i32;
    }
    /// The pieces that `n` device pixels for each `BLOCK` texels show in the window at most, and one more on each side.
    pub fn pieces(&self, n: i32) -> Point {
        let of = |room: i32| (room * BLOCK / n + 2 + SIDE - 1) / SIDE + 3;
        (of(self.window.w), of(self.window.h))
    }
    /// After a change of the corner, of the zoom, or of the window.
    fn fix(&mut self) {
        // In a very large window, texels twice as large keep the pieces few.
        while self.level < LEVELS && { let (across, down) = self.pieces(self.n); across * down > PIECES } { (self.level, self.n) = (self.level + 1, 2 * self.n); }
        let size = self.size();
        let keep = |corner: f64, room: i32| { let half = f64::from(room) / size / 2.0; (corner + half).clamp(f64::from(-FARTHEST), f64::from(FARTHEST)) - half };
        self.corner = (keep(self.corner.0, self.window.w), keep(self.corner.1, self.window.h));
        self.at = ((self.corner.0 * size).round() as i64, (self.corner.1 * size).round() as i64);
    }
    /// Show a place in the middle of the window, at a zoom.
    pub fn show(&mut self, middle: Point, percent: f64) {
        self.set_size(percent);
        let size = self.size();
        self.corner = (f64::from(middle.0) - f64::from(self.window.w) / size / 2.0, f64::from(middle.1) - f64::from(self.window.h) / size / 2.0);
        (self.goal, self.stepped) = (None, None);
        self.fix();
    }
    /// The place in the middle of the window, and the zoom in percent.
    pub fn middle(&self) -> (Point, f64) {
        let size = self.size();
        let of = |corner: f64, room: i32| (corner + f64::from(room) / size / 2.0).round() as i32;
        ((of(self.corner.0, self.window.w), of(self.corner.1, self.window.h)), self.exact())
    }
    /// Go to an area at the zoom that there is, or show all of it, as large as it fits but no larger than true size.
    pub fn go_to(&mut self, area: Area, whole: bool) {
        let middle = (area.x + area.w / 2, area.y + area.h / 2);
        let room = |size: i32| f64::from((size - 2 * EDGE * self.scale).max(16));
        let fits = (room(self.window.w) / f64::from(area.w.max(1))).min(room(self.window.h) / f64::from(area.h.max(1))) / f64::from(self.scale) * 100.0;
        // Rounded down, so that no edge of it lies outside.
        let percent = if whole { (fits * 0.98).min(100.0) } else { self.exact() };
        self.show(middle, percent);
    }

    // ---- From one to the other ----

    /// The pixel of the drawing at a place of the window, also beside the view.
    pub fn place(&self, x: i32, y: i32) -> Point {
        let of = |at: i64, v: i32, from: i32| ((at + i64::from(v - from)) * i64::from(BLOCK << self.level)).div_euclid(i64::from(self.n)).clamp(i64::from(-FARTHEST), i64::from(FARTHEST)) as i32;
        (of(self.at.0, x, self.window.x), of(self.at.1, y, self.window.y))
    }
    /// The same, if the view shows it.
    pub fn point(&self, x: i32, y: i32) -> Option<Point> { self.has(x, y).then(|| self.place(x, y)) }
    pub fn has(&self, x: i32, y: i32) -> bool { let w = self.window; x >= w.x && y >= w.y && x < w.x + w.w && y < w.y + w.h }
    fn first(&self, v: i32, at: i64, from: i32) -> i32 { ((i64::from(v) * i64::from(self.n)).div_euclid(i64::from(BLOCK << self.level)) - at) as i32 + from }
    /// The part of the window that a part of the drawing takes, with every pixel that shows any of it.
    pub fn part(&self, r: Clip) -> Clip {
        let (x, y) = (self.first(r.x, self.at.0, self.window.x), self.first(r.y, self.at.1, self.window.y));
        let end = |v: i32, at: i64, from: i32| (-(i64::from(-v) * i64::from(self.n)).div_euclid(i64::from(BLOCK << self.level)) - at) as i32 + from;
        Clip::new(x, y, end(r.x + r.w, self.at.0, self.window.x) - x, end(r.y + r.h, self.at.1, self.window.y) - y)
    }
    /// The same for what is drawn there with a line that is never thinner than a texel, and no more than the view shows.
    pub fn damage(&self, r: Clip) -> Clip {
        let by = 2 << self.level;
        super::cursors::overlap(self.part(Clip::new(r.x - by, r.y - by, r.w + 2 * by, r.h + 2 * by)), self.window)
    }
    /// The device pixel at the middle of a pixel of the drawing.
    pub fn spot(&self, p: Point) -> (i32, i32) { let (x, y) = self.exact_spot((p.0 as f32 + 0.5, p.1 as f32 + 0.5)); (x.floor() as i32, y.floor() as i32) }
    pub fn exact_spot(&self, p: (f32, f32)) -> (f32, f32) {
        let of = |v: f32, at: i64, from: i32| ((f64::from(v) * self.size() - at as f64) + f64::from(from)) as f32;
        (of(p.0, self.at.0, self.window.x), of(p.1, self.at.1, self.window.y))
    }
    /// A length on the drawing in device pixels.
    pub fn long(&self, length: i32) -> i32 { (f64::from(length) * self.size()).round() as i32 }
    /// How many pixels of the drawing some logical units of the screen are, at least one.
    pub fn units(&self, units: i32) -> i32 { ((f64::from(units * self.scale) / self.size()).round() as i32).max(1) }
    /// The part of the drawing that shows.
    pub fn area(&self) -> Area {
        let w = self.window;
        let ((x, y), (right, foot)) = (self.place(w.x, w.y), self.place(w.x + w.w - 1, w.y + w.h - 1));
        Area::new(x, y, right + 1 - x + (1 << self.level), foot + 1 - y + (1 << self.level))
    }
    /// The texels in a part of the window, with each that has any share in one of its pixels.
    pub fn texels(&self, r: Clip) -> Area {
        let first = |v: i64| (v * i64::from(BLOCK)).div_euclid(i64::from(self.n)) as i32;
        let (x, y) = (self.at.0 + i64::from(r.x - self.window.x), self.at.1 + i64::from(r.y - self.window.y));
        let (left, top) = (first(x), first(y));
        Area::new(left, top, first(x + i64::from(r.w)) + 2 - left, first(y + i64::from(r.h)) + 2 - top)
    }
    /// The blocks of texels that a part of the window shows any of: the first, and how many there are.
    pub fn blocks_in(&self, r: Clip) -> (Point, Point) {
        let of = |at: i64, v: i32, size: i32| { let block = |v: i64| (at + v).div_euclid(i64::from(self.n)) as i32; let first = block(v.into()); (first, block(i64::from(v + size - 1)) + 1 - first) };
        let ((i, across), (j, down)) = (of(self.at.0, r.x - self.window.x, r.w), of(self.at.1, r.y - self.window.y, r.h));
        ((i, j), (across, down))
    }
    /// The part of the window that some blocks of texels fill, from the block `(i, j)` on.
    pub fn blocks(&self, (i, j): Point, (across, down): Point) -> Clip {
        let first = |i: i32, at: i64, from: i32| (i64::from(i) * i64::from(self.n) - at) as i32 + from;
        Clip::new(first(i, self.at.0, self.window.x), first(j, self.at.1, self.window.y), across * self.n, down * self.n)
    }
    /// The part of the window that some texels fill, with every pixel that shows any of them.
    pub fn of_texels(&self, a: Area) -> Clip { let s = self.level; self.part(Clip::new(a.x << s, a.y << s, a.w << s, a.h << s)) }

    // ---- Moving ----

    /// Move by device pixels at once: the drawing goes the other way.
    pub fn slide(&mut self, dx: i32, dy: i32) {
        self.goal = None;
        self.shift(f64::from(dx), f64::from(dy));
    }
    fn shift(&mut self, dx: f64, dy: f64) {
        let size = self.size();
        self.corner = (self.corner.0 + dx / size, self.corner.1 + dy / size);
        self.fix();
    }
    /// Some steps of the wheel to the right and down.
    pub fn wheel(&mut self, dx: i32, dy: i32) {
        let by = STEP * f64::from(self.scale);
        let (x, y) = match self.goal { Some(Goal::By(x, y)) => (x, y), _ => (0.0, 0.0) };
        self.goal = Some(Goal::By(x + f64::from(dx) * by, y + f64::from(dy) * by));
    }
    /// Some steps of the wheel nearer, or farther off, toward a place of the window.
    pub fn zoom_wheel(&mut self, steps: i32, at: (i32, i32)) {
        let from = match self.goal { Some(Goal::Zoom { to, .. }) => to, _ => self.exact() };
        self.zoom_to(from * ZOOM.powi(steps), at);
    }
    /// To the next stop of the zoom.
    pub fn zoom_step(&mut self, nearer: bool, at: (i32, i32)) {
        let from = match self.goal { Some(Goal::Zoom { to, .. }) => to, _ => self.exact() };
        let next = if nearer { STOPS.iter().copied().find(|&stop| f64::from(stop) > from * 1.02) } else { STOPS.iter().rev().copied().find(|&stop| f64::from(stop) < from * 0.98) };
        if let Some(next) = next { self.zoom_to(next.into(), at); }
    }
    /// To a zoom in percent, toward a place of the window or, from beside the view, its middle.
    pub fn zoom_to(&mut self, percent: f64, (x, y): (i32, i32)) {
        let w = self.window;
        let at = if self.has(x, y) { (f64::from(x - w.x), f64::from(y - w.y)) } else { (f64::from(w.w) / 2.0, f64::from(w.h) / 2.0) };
        let under = match self.goal {
            Some(Goal::Zoom { under, at: before, .. }) if before == at => under,
            _ => (self.corner.0 + at.0 / self.size(), self.corner.1 + at.1 / self.size()),
        };
        self.goal = Some(Goal::Zoom { to: percent.clamp(LEAST, MOST), under, at });
    }
    /// Go on so far that a part of the drawing shows, if it does not, as the caret of a text.
    pub fn reveal(&mut self, r: Clip) {
        let (part, w, room) = (self.part(r), self.window, 2 * EDGE * self.scale);
        let of = |v: i32, size: i32, from: i32, to: i32| if v < from + room { v - from - room } else { (v + size + room - to).max(0) };
        let by = (of(part.x, part.w, w.x, w.x + w.w), of(part.y, part.h, w.y, w.y + w.h));
        if by != (0, 0) { self.goal = Some(Goal::By(by.0.into(), by.1.into())); }
    }
    pub fn moves(&self) -> bool { self.goal.is_some() }
    /// Go on to the goal. Returns whether the view changed.
    pub fn step(&mut self, now: Instant) -> bool {
        let Some(goal) = self.goal else { self.stepped = None; return false };
        let time = self.stepped.replace(now).map_or(0.016, |last| now.duration_since(last).as_secs_f64().min(0.05));
        let (before, rest) = (self.look(), 0.5f64.powf(time / HALF));
        match goal {
            Goal::By(x, y) => {
                let done = x.abs().max(y.abs()) < 1.0;
                let part = if done { 1.0 } else { 1.0 - rest };
                self.shift(x * part, y * part);
                self.goal = (!done).then_some(Goal::By(x - x * part, y - y * part));
            }
            Goal::Zoom { to, under, at } => {
                let next = to * (self.exact() / to).powf(rest);
                let was = self.n;
                self.set_size(next);
                // The last of the way is less than a step of the whole numbers.
                let done = (next / to - 1.0).abs() < 0.01 || self.n == was && (next / to - 1.0).abs() < 0.05;
                if done { self.set_size(to); }
                let size = self.size();
                self.corner = (under.0 - at.0 / size, under.1 - at.1 / size);
                self.fix();
                self.goal = (!done).then_some(goal);
            }
        }
        if self.goal.is_none() { self.stepped = None; }
        self.look() != before
    }
    /// How far a hand at that place of the window moves the view in some time, in device pixels: nothing but at an edge.
    pub fn pull(&self, (x, y): (i32, i32), time: Duration) -> (i32, i32) {
        let edge = f64::from(EDGE * self.scale);
        let of = |v: i32, from: i32, room: i32| {
            let (before, after) = (f64::from(v - from), f64::from(from + room - 1 - v));
            let deep = if before < edge { before - edge } else if after < edge { edge - after } else { return 0 };
            let speed = (deep / edge).clamp(-2.5, 2.5) * FAST * f64::from(self.scale);
            let by = speed * time.as_secs_f64();
            // At least a pixel, for a hand that goes only a little into the edge.
            if by < 0.0 { by.floor() as i32 } else { by.ceil() as i32 }
        };
        (of(x, self.window.x, self.window.w), of(y, self.window.y, self.window.h))
    }
    /// Whether a place of the window is inside it and off its edges.
    pub fn is_inside(&self, at: (i32, i32)) -> bool { self.has(at.0, at.1) && self.pull(at, Duration::from_millis(16)) == (0, 0) }
    /// Where on the view's edge an arrow stands that points to a place outside it, `inset` device pixels from the edge,
    /// and which way it points; `None` for a place inside.
    pub fn beside(&self, (x, y): (f32, f32), inset: i32) -> Option<((i32, i32), (f32, f32))> {
        let w = self.window;
        if x >= w.x as f32 && y >= w.y as f32 && x < (w.x + w.w) as f32 && y < (w.y + w.h) as f32 { return None; }
        let middle = (w.x as f32 + w.w as f32 / 2.0, w.y as f32 + w.h as f32 / 2.0);
        let (dx, dy) = (x - middle.0, y - middle.1);
        let room = |size: i32| (size as f32 / 2.0 - inset as f32).max(1.0);
        // To where the line from the middle meets the edge.
        let part = (room(w.w) / dx.abs().max(0.01)).min(room(w.h) / dy.abs().max(0.01)).min(1.0);
        let long = (dx * dx + dy * dy).sqrt().max(1.0);
        Some((((middle.0 + dx * part) as i32, (middle.1 + dy * part) as i32), (dx / long, dy / long)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn views() -> impl Iterator<Item = View> {
        [1, 2].into_iter().flat_map(|scale| [5.0, 12.0, 25.0, 40.0, 50.0, 75.0, 100.0, 130.0, 400.0, 1600.0].map(move |percent| {
            let mut view = View::new(Clip::new(301, 77, 1203, 811), scale);
            view.show((-1234, 98_765), percent);
            view
        }))
    }
    /// Each place of the window has the pixel whose part of the window it lies in, and that shows as the zoom says.
    #[test]
    fn a_place_and_its_part_of_the_window_agree_at_every_zoom() {
        for view in views() {
            for (x, y) in [(301, 77), (302, 78), (700, 400), (1503, 887)] {
                let p = view.point(x, y).unwrap();
                let r = view.part(Clip::new(p.0, p.1, 1, 1));
                assert!(x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h, "{view:?}: {x}, {y} is {p:?}, which lies at {r:?}");
                let texels = view.texels(Clip::new(x, y, 1, 1));
                assert!(texels.has((p.0 >> view.level, p.1 >> view.level)));
                assert!(view.area().has(p));
            }
            if view.level == 0 && view.n % BLOCK == 0 { assert_eq!(view.part(Clip::new(-1234, 98_765, 20, 12)).w, 20 * view.n / BLOCK); }
            let (middle, percent) = view.middle();
            assert!((middle.0 + 1234).abs() <= 20 && (middle.1 - 98_765).abs() <= 20 && (percent / view.exact() - 1.0).abs() < 0.001);
            assert!(view.n > BLOCK / 2 && (view.level == 0 || view.n <= BLOCK), "{view:?}");
        }
    }
    /// However large the window is, the pieces that it shows fit in one surface, and the zoom is what it should be.
    #[test]
    fn a_very_large_window_shows_larger_texels() {
        for size in [(2292, 1186), (3600, 1900), (4900, 2700)] {
            for percent in 10..200 {
                let mut view = View::new(Clip::new(260, 80, 900, 700), 2);
                view.show((-1234, 98_765), percent.into());
                view.set_window(Clip::new(260, 80, size.0, size.1));
                let (across, down) = view.pieces(view.n);
                assert!(across * down <= PIECES && (view.percent() - percent).abs() <= 1, "{view:?}");
                let shown = view.texels(view.window);
                let need = |at: i32, size: i32| (at + size - 1).div_euclid(SIDE) + 3 - at.div_euclid(SIDE);
                assert!(need(shown.x, shown.w) <= across && need(shown.y, shown.h) <= down, "{view:?}: {shown:?}");
            }
        }
    }
    /// What lies under the pointer stays there on the way in and out, however often.
    #[test]
    fn zooming_keeps_the_place_under_the_pointer() {
        let mut view = View::new(Clip::new(300, 80, 1200, 800), 2);
        view.show((50_000, -7_000), 100.0);
        let (at, start) = ((411, 733), Instant::now());
        let (before, mut now) = (view.place(at.0, at.1), start);
        for round in 0..40 {
            view.zoom_wheel(if round % 2 == 0 { -40 } else { 40 }, at);
            for _ in 0..200 { now += Duration::from_millis(16); view.step(now); }
            assert!(!view.moves());
            assert!((view.percent() - if round % 2 == 0 { 5 } else { 464 }).abs() <= 3, "{round}: {}", view.percent());
        }
        view.zoom_to(100.0, at);
        while view.moves() { now += Duration::from_millis(16); view.step(now); }
        let after = view.place(at.0, at.1);
        assert!((after.0 - before.0).abs() <= 1 && (after.1 - before.1).abs() <= 1, "{before:?} became {after:?}");
        assert_eq!((view.percent(), view.n, view.level), (100, 2 * BLOCK, 0));
    }
    #[test]
    fn the_view_stops_far_out_and_an_arrow_points_back() {
        let mut view = View::new(Clip::new(300, 80, 1200, 800), 1);
        assert_eq!(view.beside(view.exact_spot((0.0, 0.0)), 20), None);
        view.show((i32::MAX, i32::MIN), 1600.0);
        assert_eq!(view.middle().0, (FARTHEST, -FARTHEST));
        assert_eq!(view.place(1499, 879).0, FARTHEST);
        let ((x, y), (dx, dy)) = view.beside(view.exact_spot((0.0, 0.0)), 20).unwrap();
        assert!(view.has(x, y) && x < 900 && y > 480 && dx < 0.0 && dy > 0.0);
        view.go_to(Area::new(10, 20, 6000, 100), true);
        assert!(view.has(view.spot((10, 20)).0, view.spot((10, 20)).1) && view.has(view.spot((6009, 119)).0, 480) && view.percent() < 20);
        view.go_to(Area::new(10, 20, 40, 10), true);
        assert_eq!(view.percent(), 100);
    }
}
