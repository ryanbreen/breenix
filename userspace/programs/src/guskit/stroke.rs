//! A stroke that is being drawn, the user's own or somebody else's: the part of the drawing it
//! covers, and its pixels there.
use super::{canvas::{shape::{self, Row, Shape, Style, Within}, textures::Paint, Point}, Clip};

#[derive(Clone, Copy)]
pub struct Stroke<'a> {
    pub tool: usize,
    /// How wide its line is, in pixels.
    pub width: i32,
    pub style: Style,
    /// What it paints with: the eraser has the paper's paint.
    pub paint: Paint,
    pub points: &'a [Point],
}
impl Stroke<'_> {
    /// Whether it is a path through its points, not a shape between them.
    pub fn freehand(&self) -> bool { matches!(self.tool, 0 | 1 | 6) }
    /// Whether it is a line or a shape, which is drawn on the screen from its rows.
    pub fn is_shape(&self) -> bool { matches!(self.tool, shape::LINE | shape::RECTANGLE | shape::CIRCLE | shape::POLYGON) }
    /// What a path or a shape has painted so far there: each paint and its rows, the later ones over the
    /// earlier. All of it goes by the texels of a level (`super::scene::tiles`).
    pub fn layers(&self, within: &Within, level: u8) -> Vec<(Paint, Vec<Row>)> {
        let points: Vec<Point> = self.points.iter().map(|(x, y)| (x >> level, y >> level)).collect();
        let width = (self.width + (1 << level) / 2 >> level).max(1);
        let paint = far_off(self.paint, level).0;
        if self.freehand() { vec![(paint, shape::stroke(&points, width, if self.tool == 6 { Paint::plain(paint.color) } else { paint }, within))] }
        else { Shape { open: true, ..Shape::new(self.tool, self.style, width, &points) }.layers(paint, within) }
    }

    /// The part of the drawing that it can change.
    pub fn bounds(&self) -> Option<Clip> {
        let &(x, y) = self.points.first()?;
        let (mut x0, mut y0, mut x1, mut y1) = (x, y, x, y);
        for &(x, y) in self.points { x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y); }
        // A circle is centred on the press.
        if self.tool == shape::CIRCLE {
            let radius = shape::distance((x, y), *self.points.last()?) as i32;
            (x0, y0, x1, y1) = (x - radius, y - radius, x + radius, y + radius);
        }
        let reach = shape::reach(self.width, if self.tool == 6 { Paint::plain([0; 3]) } else { self.paint });
        Some(Clip::new(x0 - reach, y0 - reach, x1 - x0 + 2 * reach + 1, y1 - y0 + 2 * reach + 1))
    }

    /// The part of the drawing that differs once `next` takes its place.
    pub fn change(&self, next: &Stroke<'_>) -> Option<Clip> {
        let same = (self.tool, self.width, self.style, self.paint) == (next.tool, next.width, next.style, next.paint);
        let kept = if same { self.points.iter().zip(next.points).take_while(|(a, b)| a == b).count() } else { 0 };
        if kept == self.points.len() && kept == next.points.len() { return None; }
        // A path that goes on differs from its last common point.
        let from = if self.freehand() { kept.saturating_sub(1) } else { 0 };
        [self, next].into_iter()
            .filter_map(|s| Stroke { points: &s.points[from..], ..*s }.bounds())
            .reduce(super::union)
    }
}
/// A paint as it shows by the texels of a level, and by how much finer its pattern is than they are. From farther off than
/// one level a texel has the mean of a still texture.
pub fn far_off(paint: Paint, level: u8) -> (Paint, u8) {
    if level == 0 || paint.is_plain() || paint.material() != 0 { (paint, 0) } else if level == 1 { (paint, 1) } else { (Paint::plain(paint.mean()), 0) }
}
