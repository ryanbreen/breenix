//! A polygon that is being drawn: the corners set so far, and the side that follows the pointer.
//!
//! A click sets a corner, and so does the end of a drag, for a hand that draws each side. A click on
//! the first corner, a double click, or Return closes it.
use super::canvas::{shape::{distance, regular, POLYGON}, Point};
use libcollab::wire::MAX_CORNERS;

/// How near to the first corner a click closes the polygon, in the image's pixels.
const NEAR: i64 = 10;
/// How far a press moves before it is a drag, and how near and how soon a second one is a double click.
const DRAG: i64 = 6;
const DOUBLE: (i64, u64) = (4, 400);

/// What a press or a release asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step { Open, Close, Full }

#[derive(Clone, Debug)]
pub struct Polygon {
    /// Never empty.
    corners: Vec<Point>,
    /// Where the pointer is, and where a corner would go now.
    pointer: Point,
    aim: Point,
    /// The last press, and when it was.
    pressed: (Point, u64),
    /// Whether the button is down, and has moved far enough from there for a drag.
    held: bool,
    drag: bool,
    /// What shows of it: its corners, and where the next one would go.
    shown: Vec<Point>,
}
impl Polygon {
    pub fn new(at: Point, time_ms: u64) -> Self {
        Self { corners: vec![at], pointer: at, aim: at, pressed: (at, time_ms), held: true, drag: false, shown: vec![at] }
    }
    /// The pointer is at `to`, with Shift down or not, on an image of that size.
    pub fn aim(&mut self, to: Point, shift: bool, size: (usize, usize)) {
        self.pointer = to;
        let last = self.corners[self.corners.len() - 1];
        self.aim = if self.near_first() { self.corners[0] } else if shift { regular(POLYGON, last, to, size) } else { to };
        self.drag |= self.held && distance(self.pressed.0, to) >= DRAG;
        self.show();
    }
    /// Shift went down or up.
    pub fn turn(&mut self, shift: bool, size: (usize, usize)) { self.aim(self.pointer, shift, size); }
    fn near_first(&self) -> bool { self.corners.len() > 2 && distance(self.corners[0], self.pointer) <= NEAR }
    /// Whether a click would close it now.
    pub fn closes(&self) -> bool { self.near_first() }
    /// A press where the pointer is.
    pub fn press(&mut self, time_ms: u64) -> Step {
        let double = distance(self.pressed.0, self.pointer) <= DOUBLE.0 && time_ms.saturating_sub(self.pressed.1) <= DOUBLE.1;
        (self.pressed, self.held, self.drag) = ((self.pointer, time_ms), true, false);
        if self.near_first() || double && self.corners.len() > 1 { return Step::Close; }
        if double { Step::Open } else { self.set() }
    }
    /// The button went up.
    pub fn release(&mut self) -> Step {
        let drag = std::mem::take(&mut self.drag) && std::mem::take(&mut self.held);
        self.held = false;
        if !drag { Step::Open } else if self.near_first() { Step::Close } else { self.set() }
    }
    fn set(&mut self) -> Step {
        if self.corners.last() == Some(&self.aim) { return Step::Open; }
        if self.corners.len() == MAX_CORNERS { return Step::Full; }
        self.corners.push(self.aim);
        self.show();
        Step::Open
    }
    /// Take back the last corner; returns whether one is left.
    pub fn back(&mut self) -> bool {
        self.corners.pop();
        self.show();
        self.let_go();
        !self.corners.is_empty()
    }
    /// The button is no longer this window's.
    pub fn let_go(&mut self) { (self.held, self.drag) = (false, false); }
    /// What a move of the pointer changes on the screen.
    pub fn mark(&self) -> (Point, bool) { (self.aim, self.near_first()) }
    pub fn corners(&self) -> &[Point] { &self.corners }
    /// Its corners once it is placed, with the one that a drag under way would set.
    pub fn finished(mut self) -> Vec<Point> {
        if self.drag && !self.near_first() { self.set(); }
        self.corners
    }
    fn show(&mut self) {
        let next = (self.corners.last() != Some(&self.aim)).then_some(self.aim);
        self.shown.clear();
        self.shown.extend(self.corners.iter().copied().chain(next));
    }
    pub fn points(&self) -> &[Point] { &self.shown }
}
