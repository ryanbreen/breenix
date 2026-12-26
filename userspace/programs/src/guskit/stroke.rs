//! A stroke that is being drawn, the user's own or somebody else's: the part of the image it
//! covers, and its pixels.
use super::{canvas::{shape::{self, Row, Shape, Style, Within}, textures::Paint, Canvas, Point}, Clip};

#[derive(Clone, Copy)]
pub struct Stroke<'a> {
    pub tool: usize,
    /// How wide its line is, in pixels.
    pub width: i32,
    pub style: Style,
    pub paint: Paint,
    pub points: &'a [Point],
}
impl Stroke<'_> {
    /// Whether it is a path through its points, not a shape between them.
    pub fn freehand(&self) -> bool { matches!(self.tool, 0 | 1 | 6) }
    /// Whether it is a line or a shape, which is drawn on the screen from its rows.
    pub fn is_shape(&self) -> bool { matches!(self.tool, shape::LINE | shape::RECTANGLE | shape::CIRCLE | shape::POLYGON) }
    fn shape(&self, open: bool) -> Shape<'_> { Shape { open, ..Shape::new(self.tool, self.style, self.width, self.points) } }
    /// What a path or a shape has painted so far there: each paint and its rows, the later ones over the
    /// earlier.
    pub fn layers(&self, within: &Within) -> Vec<(Paint, Vec<Row>)> {
        if self.freehand() { vec![(self.ink(), shape::stroke(self.points, self.width, self.ink(), within))] } else { self.shape(true).layers(self.paint, within) }
    }
    /// What it paints with: the eraser has the paper's white.
    pub fn ink(&self) -> Paint { if self.tool == 6 { Paint::plain([255; 3]) } else { self.paint } }

    /// The part of an image of that size that it can change.
    pub fn bounds(&self, (width, height): (usize, usize)) -> Option<Clip> {
        let &(x, y) = self.points.first()?;
        let (width, height) = (width as i32, height as i32);
        // Fill can reach the whole connected component.
        if self.tool == 5 { return Some(Clip::new(0, 0, width, height)); }
        let (mut x0, mut y0, mut x1, mut y1) = (x, y, x, y);
        for &(x, y) in self.points { x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y); }
        // A circle is centred on the press.
        if self.tool == shape::CIRCLE {
            let radius = shape::distance((x, y), *self.points.last()?) as i32;
            (x0, y0, x1, y1) = (x - radius, y - radius, x + radius, y + radius);
        }
        let reach = shape::reach(self.width, self.ink());
        x0 = (x0 - reach).max(0); y0 = (y0 - reach).max(0);
        x1 = (x1 + reach + 1).min(width); y1 = (y1 + reach + 1).min(height);
        (x1 > x0 && y1 > y0).then_some(Clip::new(x0, y0, x1 - x0, y1 - y0))
    }

    /// Paint it on the image, finished.
    pub fn draw(&self, image: &mut Canvas) {
        let Some(&first) = self.points.first() else { return };
        if self.is_shape() { image.shape(&self.shape(false), self.paint); }
        else if self.tool == 5 { image.fill_with(first, self.paint); }
        else { image.stroke(self.points, self.width, self.ink()); }
    }

    /// Draw it on `patch`, which is the part of the image at `area`. The segments that do not
    /// reach the patch cost nothing, however long the stroke is.
    pub fn draw_on(&self, patch: &mut Canvas, area: Clip) {
        let points: Vec<Point> = self.points.iter().map(|&(x, y)| (x - area.x, y - area.y)).collect();
        let whole = Stroke { points: &points, ..*self };
        if !self.freehand() || points.len() == 1 { return whole.draw(patch); }
        let mut from = 0;
        for i in 1..=points.len() {
            let near = i < points.len() && Stroke { points: &points[i - 1..=i], ..*self }.bounds((area.w as usize, area.h as usize)).is_some();
            if near { continue; }
            if i - from > 1 { Stroke { points: &points[from..i], ..*self }.draw(patch); }
            from = i;
        }
    }

    /// The part of an image of that size that differs once `next` takes its place.
    pub fn change(&self, next: &Stroke<'_>, size: (usize, usize)) -> Option<Clip> {
        let same = (self.tool, self.width, self.style, self.paint) == (next.tool, next.width, next.style, next.paint);
        let kept = if same { self.points.iter().zip(next.points).take_while(|(a, b)| a == b).count() } else { 0 };
        if kept == self.points.len() && kept == next.points.len() { return None; }
        // A path that goes on differs from its last common point.
        let from = if self.freehand() { kept.saturating_sub(1) } else { 0 };
        [self, next].into_iter()
            .filter_map(|s| Stroke { points: &s.points[from..], ..*s }.bounds(size))
            .reduce(super::union)
    }
}
