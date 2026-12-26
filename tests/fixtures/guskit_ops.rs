//! What a user of Gus Kit can do to a drawing, by chance.
use super::{canvas::textures::{Paint, TEXTURES}, scene::Drawing};
use libcollab::{coverage, wire::{Area, Change, DrawOp, Id, Look, Point}};

/// Numbers that a seed gives, by a plain linear generator, whether each paint gets a color of its own, and the upper
/// left corner of the part of the drawing that they are for.
pub struct Dice(pub u64, pub bool, pub Point);
impl Dice {
    pub fn next(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) % u64::from(n)) as u32
    }
    pub fn point(&mut self, (w, h): (usize, usize)) -> Point { (self.2.0 + self.next(w as u32 + 20) as i32 - 10, self.2.1 + self.next(h as u32 + 20) as i32 - 10) }
    /// A place inside.
    pub fn inside(&mut self, (w, h): (usize, usize)) -> Point { (self.2.0 + self.next(w as u32) as i32, self.2.1 + self.next(h as u32) as i32) }
    pub fn paint(&mut self) -> Paint {
        let colors = [[0, 0, 0], [200, 30, 30], [40, 160, 60], [255, 255, 255], [20, 60, 220]];
        let color = if self.1 { std::array::from_fn(|_| self.next(256) as u8) } else { colors[self.next(5) as usize] };
        Paint { texture: if self.next(2) == 0 { 0 } else { self.next(TEXTURES.len() as u32) as u8 }, color }
    }
}
pub fn look(width: u8, line: Option<Paint>, inside: Option<Paint>) -> Look { Look { width, line: line.map(Into::into), inside: inside.map(Into::into), edge: None } }
pub fn stroke(width: u8, paint: Paint, points: &[Point]) -> DrawOp { DrawOp::Stroke { gesture: 1, part: 0, tool: 1, look: look(width, Some(paint), None), points: points.into() } }
pub fn erase(width: u8, points: &[Point]) -> DrawOp { DrawOp::Stroke { gesture: 1, part: 0, tool: 6, look: look(width, Some(Paint::plain([255; 3])), None), points: points.into() } }
pub fn shape(tool: u8, width: u8, line: Option<Paint>, inside: Option<Paint>, points: &[Point]) -> DrawOp { DrawOp::Shape { gesture: 1, tool, look: look(width, line, inside), points: points.into() } }
pub fn fill(at: Point, paint: Paint) -> DrawOp { DrawOp::Fill { gesture: 0, at, paint: paint.into() } }
pub fn place(thing: Id, to: Area, shift: Point) -> DrawOp { DrawOp::Change { thing, change: Change::Place { to, shift } } }
/// Something that a user can do on such a picture.
pub fn some_op(dice: &mut Dice, size: (usize, usize), drawing: &Drawing) -> DrawOp {
    let width = [1, 2, 5, 11][dice.next(4) as usize];
    let points = |dice: &mut Dice, n: u32| (0..n).map(|_| dice.point(size)).collect::<Vec<_>>();
    match dice.next(12) {
        0 | 1 => { let n = 1 + dice.next(5); let points = points(dice, n); stroke(width, dice.paint(), &points) }
        2 => { let n = 1 + dice.next(3); let points = points(dice, n); erase(width, &points) }
        3 | 4 => { let tool = [2, 3, 4][dice.next(3) as usize]; let (line, inside) = lines(dice); let points = points(dice, 2); shape(tool, width, line, inside, &points) }
        5 => { let n = 3 + dice.next(3); let points = points(dice, n); let (line, inside) = lines(dice); shape(9, width, line, inside, &points) }
        6 | 7 => { let at = dice.inside(size); fill(at, dice.paint()) }
        8 => {
            let (w, h) = (4 + dice.next(20) as u16, 3 + dice.next(9) as u16);
            let levels: Vec<u8> = (0..usize::from(w) * usize::from(h)).map(|i| if i % 7 < 3 { 15 } else if dice.1 { 0 } else { dice.next(16) as u8 }).collect();
            let at = dice.point(size);
            DrawOp::Letters { gesture: 1, part: 0, paint: dice.paint().into(), area: Area::new(at.0, at.1, w.into(), h.into()), coverage: coverage::pack(&levels).into() }
        }
        _ => {
            let at = dice.inside(size);
            let Some(id) = pick(drawing, at, 4) else { return fill(dice.2, dice.paint()) };
            let thing = drawing.thing(id).unwrap();
            let (at, shift) = (thing.place(), thing.shift());
            let by = (dice.next(30) as i32 - 15, dice.next(30) as i32 - 15);
            match dice.next(6) {
                0 | 1 => place(id, at.moved(by), (shift.0 + by.0, shift.1 + by.1)),
                2 | 3 => place(id, Area { w: (at.w + by.0).max(1), h: (at.h + by.1).max(1), ..at }, shift),
                4 => match thing.points() {
                    Some(mut points) => { let n = dice.next(points.len() as u32) as usize; points[n] = dice.point(size); DrawOp::Change { thing: id, change: Change::Points(points.into()) } }
                    None => DrawOp::Change { thing: id, change: Change::Remove },
                },
                _ => { let look = Look { width, line: Some(dice.paint().into()), ..thing.look() }; DrawOp::Change { thing: id, change: Change::Look(look) } }
            }
        }
    }
}
/// What a press there takes.
pub fn pick(drawing: &Drawing, at: Point, near: i32) -> Option<Id> { drawing.shows(at, near).or_else(|| drawing.around(at)) }
pub fn lines(dice: &mut Dice) -> (Option<Paint>, Option<Paint>) {
    match dice.next(3) { 0 => (Some(dice.paint()), None), 1 => (None, Some(dice.paint())), _ => (Some(dice.paint()), Some(dice.paint())) }
}
