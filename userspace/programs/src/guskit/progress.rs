//! What is being drawn, by the user and by the others, over the drawing until it is a part of it: by the texels that the
//! drawing shows by.
use super::{canvas::{shape::Style, textures::Paint, Point}, living::{self, stacked, Fills, Living, Sketch, Walls}, paint::kind, shapes, stroke::{far_off, Stroke}, union, Clip, Color, Surface};

/// What the shapes in hand were made for.
#[derive(PartialEq)]
struct Made { shapes: Vec<(usize, i32, Style, Paint, Vec<Point>)>, part: Clip, level: u8 }
enum Part { Rows(Paint, Vec<Clip>), Sketch(Sketch, Clip) }

/// A shape can take long to find its rows, and stays as it is while something else moves: it is kept. A freehand path
/// changes all the time, and only what a frame draws of it is looked for.
#[derive(Default)]
pub struct Progress { made: Option<Made>, parts: Vec<Part>, walls: Walls }
impl Progress {
    /// Have the shapes ready in a part of the drawing, in texels of a level.
    pub fn prepare<'a>(&mut self, strokes: impl Iterator<Item = Stroke<'a>>, part: Clip, level: u8) -> Result<(), String> {
        let shapes = strokes.filter(Stroke::is_shape).map(|s| (s.tool, s.width, s.style, s.paint, s.points.to_vec())).collect();
        let made = Made { shapes, part, level };
        if self.made.as_ref() == Some(&made) { return Ok(()); }
        self.made = None;
        let mut sketches: Vec<Sketch> = std::mem::take(&mut self.parts).into_iter().filter_map(|part| if let Part::Sketch(sketch, _) = part { Some(sketch) } else { None }).collect();
        let within = (part.x..part.x + part.w, part.y..part.y + part.h);
        for (tool, width, style, paint, points) in &made.shapes {
            for (paint, rows) in (Stroke { tool: *tool, width: *width, style: *style, paint: *paint, points }).layers(&within, level) {
                let parts = stacked(rows.clone());
                if paint.is_plain() || paint.material() != 0 { self.parts.push(Part::Rows(paint, parts)); continue; }
                let Some(all) = parts.into_iter().reduce(union) else { continue };
                let old = (!sketches.is_empty()).then(|| sketches.remove(0));
                self.parts.push(Part::Sketch(self.walls.sketch(old, (paint, level), rows, part)?, all));
            }
        }
        if self.parts.is_empty() { self.walls.clear(); }
        self.made = Some(made);
        Ok(())
    }
    /// Draw a part of all that is in progress, on a surface that has the drawing's first texel at `origin`. A shape can stay
    /// open for long, so the pens and the erasers show over all shapes, whoever holds them.
    pub fn draw<'a>(&self, fb: &mut Surface, living: &Living, strokes: impl Iterator<Item = Stroke<'a>>, region: Clip, origin: Point, level: u8) {
        for part in &self.parts {
            match part { Part::Rows(paint, parts) => draw_parts(fb, living, (*paint, 0), parts, origin), Part::Sketch(sketch, all) => sketch.draw(fb, *all, origin) }
        }
        let within = (region.x..region.x + region.w, region.y..region.y + region.h);
        for stroke in strokes.filter(Stroke::freehand) {
            let far = far_off(stroke.paint, level).1;
            for (paint, rows) in stroke.layers(&within, level) { draw_parts(fb, living, (paint, far), &stacked(rows), origin); }
        }
    }
}
/// Fill parts of the drawing with a paint, as an area of it is filled.
fn draw_parts(fb: &mut Surface, living: &Living, paint: (Paint, u8), parts: &[Clip], origin: Point) {
    if let Some(kind) = kind(paint.0) { return living.draw_texels(fb, kind, parts, origin); }
    if paint.0.is_plain() {
        let [r, g, b] = paint.0.color;
        return shapes::fill_rects(fb, &parts.iter().map(|p| Clip::new(origin.0 + p.x, origin.1 + p.y, p.w, p.h)).collect::<Vec<_>>(), Color::rgb(r, g, b));
    }
    let mut fills = Fills::default();
    for part in parts { living::pattern(fb, &mut fills, paint, *part, origin, 1); }
    fills.draw(fb);
}
