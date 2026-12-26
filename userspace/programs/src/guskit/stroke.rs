//! A stroke that is being drawn, the user's own or somebody else's: the part of the image it
//! covers, and its pixels.
use super::{canvas::{area, textures::Paint, Canvas, Point, Radius}, layout::BRUSH_RADII, Clip};

#[derive(Clone, Copy)]
pub struct Stroke<'a> {
    pub tool: usize,
    pub size: usize,
    pub paint: Paint,
    pub points: &'a [Point],
}
impl Stroke<'_> {
    /// Whether it is a path through its points, not a shape between two of them.
    fn freehand(&self) -> bool { matches!(self.tool, 0 | 1 | 6) }
    /// Whether it is an area that one texture covers, which is drawn on the screen as a whole.
    pub fn is_area(&self) -> bool { self.textured() && matches!(self.tool, 3 | 4) }
    /// The rows of that area, in the image's pixels.
    pub fn area(&self, size: (usize, usize)) -> Vec<Clip> {
        let (Some(&first), Some(&last)) = (self.points.first(), self.points.last()) else { return Vec::new() };
        area(self.tool as u8, first, last, size).into_iter().map(|(y, x)| Clip::new(x.start, y, x.end - x.start, 1)).collect()
    }
    /// Whether it is drawn with a texture, which the eraser never is.
    fn textured(&self) -> bool { !self.paint.is_plain() && self.tool != 6 }
    /// How far from its points it paints.
    fn radius(&self) -> i32 {
        match self.tool {
            6 => BRUSH_RADII[self.size],
            // A texture widens the pen and the line (`Canvas::textured`), and spray paint every stroke.
            0..=2 if self.textured() => self.paint.reach(BRUSH_RADII[if self.tool == 0 { 0 } else { self.size }]),
            1 => BRUSH_RADII[self.size],
            _ => 0,
        }
    }

    /// The part of an image of that size that it can change.
    pub fn bounds(&self, (width, height): (usize, usize)) -> Option<Clip> {
        let &(x, y) = self.points.first()?;
        let (width, height) = (width as i32, height as i32);
        // Fill can reach the whole connected component. Circle is centred on
        // the press; the L1 radius conservatively bounds its Euclidean radius.
        if self.tool == 5 { return Some(Clip::new(0, 0, width, height)); }
        let (mut x0, mut y0, mut x1, mut y1) = (x, y, x, y);
        for &(x, y) in self.points { x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y); }
        if self.tool == 4 {
            let &(last_x, last_y) = self.points.last()?;
            let radius = (last_x - x).abs() + (last_y - y).abs();
            (x0, y0, x1, y1) = (x - radius, y - radius, x + radius, y + radius);
        }
        let radius = self.radius();
        x0 = (x0 - radius).max(0); y0 = (y0 - radius).max(0);
        x1 = (x1 + radius + 1).min(width); y1 = (y1 + radius + 1).min(height);
        (x1 > x0 && y1 > y0).then_some(Clip::new(x0, y0, x1 - x0, y1 - y0))
    }

    pub fn draw(&self, image: &mut Canvas) {
        let (Some(&first), Some(&last)) = (self.points.first(), self.points.last()) else { return };
        if self.textured() { return image.textured(self.tool as u8, self.points, BRUSH_RADII[self.size], self.paint); }
        let color = self.paint.color;
        let radius = match self.size { 0 => Radius::Small, 1 => Radius::Medium, _ => Radius::Large };
        match self.tool {
            0 => image.pencil(self.points, color), 1 => image.brush(self.points, radius, color),
            2 => image.line(first, last, color), 3 => image.rectangle(first, last, color),
            4 => image.circle(first, last, color), 5 => image.fill(first, color),
            _ => image.erase(self.points, radius),
        }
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
        let same = (self.tool, self.size, self.paint) == (next.tool, next.size, next.paint);
        let kept = if same { self.points.iter().zip(next.points).take_while(|(a, b)| a == b).count() } else { 0 };
        if kept == self.points.len() && kept == next.points.len() { return None; }
        // A path that goes on differs from its last common point.
        let from = if self.freehand() { kept.saturating_sub(1) } else { 0 };
        [self, next].into_iter()
            .filter_map(|s| Stroke { points: &s.points[from..], ..*s }.bounds(size))
            .reduce(super::union)
    }
}
