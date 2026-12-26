//! The Select tool: which thing of the drawing this user has chosen, what the pointer takes hold of on it, and what the
//! hand makes of it.
//!
//! A chosen thing has a box with a handle at each corner and at each side, and a line or a polygon a mark on each of its
//! own points. A handle, the box's line, and the outline of a shape pull at the box: the side or the corner that is
//! nearest goes with the hand, and the opposite one stays. Any other part of it moves it.
//!
//! What a hand does is one `Change`, which says how the thing is afterwards, reckoned from how it was at the press. So
//! pulling back and forth loses nothing, and all of a drag is one step of undo. It is no part of the drawing until the
//! hand lets go (`App::commit`); until then `Drawing::lift` shows it.
use super::{canvas::{shape::Style, textures::{edge, Paint}, Point}, collab, scene::{lift::Lift, Drawing, Thing}, Clip};
use libcollab::wire::{Area, Change, Id, Look, Picture};

/// How far a handle reaches from its middle, and how far from it a press still takes it: a child's hand is not exact.
pub const HANDLE: i32 = 9;
const TAKES: i32 = 16;
/// The same for the mark on a point.
pub const POINT: i32 = 8;
/// How far the box keeps from the thing, and from one whose points have marks of their own.
const ROOM: (i32, i32) = (8, 24);
/// The smallest box, so that its corners stay apart.
const LEAST: i32 = 44;
/// How near to an outline, or to the box's line, a press takes it.
const NEAR: i32 = 6;
/// How far the pointer moves with the button down before that is a drag.
const DRAG: i32 = 3;
/// A thing is pulled no smaller than this, unless it was.
const SMALLEST: i32 = 6;

/// What the pointer has hold of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grip {
    Move,
    /// A side or a corner of the box: -1, 0, or 1 across and down.
    Pull(i32, i32),
    /// One of the thing's own points.
    Point(usize),
}
impl Grip {
    pub fn pointer(self) -> libbui::pointer::Shape {
        use libbui::pointer::Shape;
        match self {
            Self::Pull(0, _) => Shape::ResizeRows,
            Self::Pull(_, 0) => Shape::ResizeColumns,
            Self::Pull(x, y) if x == y => Shape::ResizeFalling,
            Self::Pull(..) => Shape::ResizeRising,
            Self::Move | Self::Point(_) => Shape::Hand,
        }
    }
}

/// The box round a thing as the window shows it, on a picture that lies there: its handles never leave the picture.
pub fn frame(thing: &Thing, picture: Area) -> Area {
    let b = thing.bounds().wider(if thing.points().is_some() { ROOM.1 } else { ROOM.0 });
    let fit = |at: i32, size: i32, from: i32, room: i32| {
        let grow = (LEAST - size).max(0);
        let (low, high) = (from + HANDLE + 1, from + room - HANDLE - 1);
        let start = (at - grow / 2).clamp(low, (high - LEAST).max(low));
        (start, (at + size + grow - grow / 2).clamp(start + LEAST.min(high - low), high.max(start + 1)) - start)
    };
    let ((x, w), (y, h)) = (fit(b.x, b.w, picture.x, picture.w), fit(b.y, b.h, picture.y, picture.h));
    Area::new(x, y, w, h)
}
/// The middles of the handles of a thing's box, each with what it pulls. A side too short for one between those of its
/// corners has none.
pub fn handles(thing: &Thing, frame: Area) -> Vec<(Point, Grip)> {
    let (wide, high) = thing.stretches();
    let mut all = Vec::new();
    for (gx, gy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
        // A line that is level has nothing to pull up or down.
        if gx != 0 && !wide || gy != 0 && !high { continue; }
        if gx == 0 && frame.w < 6 * HANDLE || gy == 0 && frame.h < 6 * HANDLE { continue; }
        all.push(((frame.x + (frame.w - 1) * (gx + 1) / 2, frame.y + (frame.h - 1) * (gy + 1) / 2), Grip::Pull(gx, gy)));
    }
    all
}
/// How far a press may be from an outline: less on something small, which must still be there to be moved.
fn near(thing: &Thing) -> i32 {
    let place = thing.place();
    let line = thing.look().line.map_or(0, |_| i32::from(thing.look().width) / 2);
    line.max(NEAR.min(place.w.min(place.h) / 10)).max(1)
}
/// The side or the corner of a thing's box that is nearest to a place on its outline.
fn nearest(thing: &Thing, at: Point) -> Grip {
    let place = thing.place();
    let (wide, high) = thing.stretches();
    // How far across the box, in 256ths, and how far that is from the nearer side.
    let part = |at: i32, from: i32, size: i32| { let p = ((at - from) * 256 / size.max(1)).clamp(0, 256); (if p < 128 { -1 } else { 1 }, p.min(256 - p)) };
    let ((x, dx), (y, dy)) = (part(at.0, place.x, place.w), part(at.1, place.y, place.h));
    match (wide, high) {
        (true, true) if dx < 60 && dy < 60 => Grip::Pull(x, y),
        (true, true) if dx <= dy => Grip::Pull(x, 0),
        (_, true) => Grip::Pull(0, y),
        (true, false) => Grip::Pull(x, 0),
        (false, false) => Grip::Move,
    }
}
/// What a press on the outline of a thing takes hold of, if it is there.
fn outline(thing: &Thing, at: Point) -> Option<Grip> { (thing.is_closed() && thing.passes(at, near(thing))).then(|| nearest(thing, at)) }
/// What a press takes hold of on a chosen thing, without regard to what lies over it: a mark or a handle, its
/// outline, or the line of its box.
pub fn grip(thing: &Thing, picture: Area, at: Point) -> Option<Grip> {
    let frame = frame(thing, picture);
    let away = |p: Point| { let (x, y) = (i64::from(p.0 - at.0), i64::from(p.1 - at.1)); x * x + y * y };
    let points = thing.points().unwrap_or_default().into_iter().enumerate().map(|(i, p)| (p, Grip::Point(i)));
    let near = points.chain(handles(thing, frame)).map(|(p, grip)| (away(p), grip)).min_by_key(|(away, _)| *away);
    // On the thing itself only the mark is taken where the thing is small, for the rest of it to move it.
    let place = thing.place();
    let takes = if thing.covers(Area::new(at.0, at.1, 1, 1)) { TAKES.min((place.w.min(place.h) / 5).max(POINT)) } else { TAKES };
    if let Some((_, grip)) = near.filter(|(away, _)| *away <= i64::from(takes * takes)) { return Some(grip); }
    outline(thing, at).or_else(|| {
        let on = |v: i32, side: i32| (v - side).abs() <= NEAR;
        let (left, right, top, foot) = (on(at.0, frame.x), on(at.0, frame.x + frame.w - 1), on(at.1, frame.y), on(at.1, frame.y + frame.h - 1));
        let (wide, high) = thing.stretches();
        let beside = frame.wider(NEAR).has(at);
        if beside && wide && (left || right) { Some(Grip::Pull(if left { -1 } else { 1 }, 0)) }
        else if beside && high && (top || foot) { Some(Grip::Pull(0, if top { -1 } else { 1 })) } else { None }
    })
}

/// What becomes of a thing that was as `start` when the hand took it by `grip` and moved by `by` since: with `even`,
/// it keeps its proportions. Some of it stays on the picture.
pub fn moved(start: &Thing, grip: Grip, by: Point, even: bool, picture: Area) -> Change {
    let (place, shift) = (start.place(), start.shift());
    match grip {
        Grip::Point(n) => {
            let mut points = start.points().unwrap_or_default();
            // The points of a drawing lie on the picture, but the hand can have taken one that was moved off it.
            if let Some(p) = points.get_mut(n) { *p = ((p.0 + by.0).clamp(picture.x - 200, picture.x + picture.w + 200), (p.1 + by.1).clamp(picture.y - 200, picture.y + picture.h + 200)); }
            Change::Points(points.into())
        }
        Grip::Move => {
            // As much stays as a hand can take again.
            let keep = |at: i32, size: i32, from: i32, room: i32, by: i32| { let part = size.min(24); by.clamp((from + part - size - at).min(0), (from + room - part - at).max(0)) };
            let by = (keep(place.x, place.w, picture.x, picture.w, by.0), keep(place.y, place.h, picture.y, picture.h, by.1));
            let to = place.moved(by);
            let by = if to.shared(picture) == to { by } else { kept(start, by, picture) };
            Change::Place { to: place.moved(by), shift: (shift.0 + by.0, shift.1 + by.1) }
        }
        Grip::Pull(gx, gy) => {
            let (wide, high) = start.stretches();
            let most = (picture.w + picture.h) * 2;
            let size = |size: i32, g: i32, by: i32| (size + g * by).clamp(size.min(SMALLEST), most.max(size));
            let (mut w, mut h) = (size(place.w, gx, by.0), size(place.h, gy, by.1));
            if even && wide && high {
                let of = |a: i32, b: i32, c: i32| ((i64::from(a) * i64::from(b) + i64::from(c) / 2) / i64::from(c).max(1)).clamp(1, i64::from(most)) as i32;
                // The larger of the two goes with the hand, and the other one after it.
                if gy == 0 || gx != 0 && i64::from(w) * i64::from(place.h) >= i64::from(h) * i64::from(place.w) { h = of(place.h, w, place.w); } else { w = of(place.w, h, place.h); }
            }
            // The opposite side stays; one that only follows grows to both sides.
            let at = |at: i32, old: i32, new: i32, g: i32| match g { 1 => at, 0 => at - (new - old) / 2, _ => at + old - new };
            Change::Place { to: Area::new(at(place.x, place.w, w, gx), at(place.y, place.h, h, gy), w, h), shift }
        }
    }
}

/// How far a thing goes instead of `by`, which takes a part of its box off the picture, for the hand to find some of the
/// thing itself there again: a line from corner to corner leaves most of its box bare. No farther in than it was.
fn kept(start: &Thing, by: Point, picture: Area) -> Point {
    let place = start.place();
    let deep = |size: i32, room: i32| size.min(24).min(room - 1) / 2;
    let (x, y) = (deep(place.w, picture.w), deep(place.h, picture.h));
    [(x, y), (0, 0)].into_iter().map(|(x, y)| Area::new(picture.x + x, picture.y + y, picture.w - 2 * x, picture.h - 2 * y))
        .find(|part| start.covers(*part)).and_then(|part| start.nearest(by, part)).unwrap_or(by)
}
/// Whether a change that the hand makes of a thing leaves some of it on the picture, if there was any.
fn stays(start: &Thing, change: &Change, picture: Area) -> bool {
    start.changed(change).is_some_and(|new| { let all = new.bounds(); all.shared(picture) == all || new.covers(picture) || !start.covers(picture) })
}

/// The style of a thing as the palette shows it.
pub fn style(thing: &Thing) -> Style { if thing.look().line.is_none() { Style::Filled } else if thing.is_full() { Style::Both } else { Style::Outline } }
/// A look with another paint: that of the inside if there is one, with an outline that was its darker shade, or that
/// of the line.
pub fn painted(thing: &Thing, paint: Paint) -> Look {
    let (old, mut look) = (thing.paint(), thing.look());
    let to = Some(paint.into());
    if thing.is_full() {
        look.inside = to;
        if look.line == Some(Paint::plain(edge(old)).into()) { look.line = Some(Paint::plain(edge(paint)).into()); }
    } else { look.line = to; }
    look
}
/// A look with a line as wide as that.
pub fn widened(thing: &Thing, width: i32) -> Look { Look { width: width.clamp(1, 255) as u8, ..thing.look() } }
/// A look in another style. A line that only a line can show in one gets the width that such a texture needs.
pub fn styled(thing: &Thing, style: Style) -> Look { Look { edge: thing.look().edge, ..collab::look(thing.look().width.into(), style, thing.paint()) } }

/// What this user chose, and what the hand is doing with it.
#[derive(Default)]
pub struct Select {
    pub id: Option<Id>,
    drag: Option<Drag>,
    pub hold: Option<Hold>,
    /// The arrow key that moved it last: its release ends that step, and no other key's does.
    pub arrow: u32,
    /// The color and the texture that this user painted with before a chosen thing showed its own in the palette.
    pub own: Option<(u16, u8, u8, Option<[u8; 3]>, u8)>,
    /// The picture while this user or another has something in hand, and the part of the image that differs since the
    /// last frame.
    pub lift: Option<Lift>,
    pub changed: Option<Clip>,
    /// The part of the image that the box and the marks took on the last frame.
    pub marked: Option<Clip>,
}
/// The hand, since a press. `over` is another thing that shows where it took hold of this one.
struct Drag { grip: Grip, from: Point, start: Thing, moves: bool, over: Option<Id> }
/// A change that is not on the drawing yet.
#[derive(Clone, Debug, PartialEq)]
pub struct Hold {
    pub id: Id,
    pub change: Change,
    /// Its number once it was sent to a session's host, which has not answered yet: until then it stays in hand, for the
    /// thing not to jump back.
    pub sent: Option<u32>,
}
impl Select {
    /// Whether the hand has hold of something.
    pub fn drags(&self) -> bool { self.drag.is_some() }
    pub fn grip(&self) -> Option<Grip> { self.drag.as_ref().map(|drag| drag.grip) }
    /// The change that is in hand and was not sent.
    pub fn changes(&self) -> Option<(Id, &Change)> { self.hold.as_ref().filter(|hold| hold.sent.is_none()).map(|hold| (hold.id, &hold.change)) }
    /// What a press at a place takes: a thing and by what. The chosen thing's own handles and outline come first, then
    /// the chosen thing where it lies, also under another, then what shows there, then the chosen thing by its box, and
    /// last what is round there. `chosen` is the chosen thing as the window shows it.
    pub fn take(&self, drawing: &Drawing, chosen: Option<&Thing>, at: Point) -> Option<(Id, Grip)> {
        let picture = drawing.picture();
        let mine = self.id.zip(chosen);
        if let Some((id, thing)) = mine { if let Some(grip) = grip(thing, picture, at) { return Some((id, grip)); } }
        let shows = drawing.shows(at, NEAR);
        if let Some((id, _)) = mine.filter(|(id, thing)| shows == Some(*id) || thing.covers(Area::new(at.0, at.1, 1, 1)) || shows.is_none() && frame(thing, picture).has(at)) { return Some((id, Grip::Move)); }
        let id = shows.or_else(|| drawing.around(at))?;
        Some((id, drawing.thing(id).and_then(|thing| outline(thing, at)).unwrap_or(Grip::Move)))
    }
    /// The hand takes hold of a thing. `shows` is the one that shows there.
    pub fn press(&mut self, id: Id, grip: Grip, from: Point, start: Thing, shows: Option<Id>) {
        self.id = Some(id);
        self.drag = Some(Drag { grip, from, start, moves: false, over: shows.filter(|&over| over != id && grip == Grip::Move) });
    }
    /// The hand is at a place.
    pub fn go(&mut self, at: Point, even: bool, picture: Area) {
        let (Some(id), Some(drag)) = (self.id, &mut self.drag) else { return };
        let by = (at.0 - drag.from.0, at.1 - drag.from.1);
        drag.moves |= by.0.abs().max(by.1.abs()) >= DRAG;
        if !drag.moves { return; }
        let change = moved(&drag.start, drag.grip, by, even, picture);
        // What a session would refuse, and what nobody could take again, goes no farther than it was.
        if Picture(picture).takes_change(&change) && stays(&drag.start, &change, picture) { self.hold = Some(Hold { id, change, sent: None }); }
    }
    /// The hand lets go. What it did stays in `hold`. A press that moved nothing was meant for the thing that shows
    /// there: it returns that one, if it is another.
    pub fn release(&mut self) -> Option<Id> { self.drag.take().filter(|drag| !drag.moves)?.over }
    /// Put back what the hand did. Returns whether it did anything.
    pub fn put_back(&mut self) -> bool {
        let drags = self.drag.take().is_some();
        self.hold.take_if(|hold| hold.sent.is_none()).is_some() || drags
    }
    /// A step with the arrow keys, from how the thing is now.
    pub fn nudge(&mut self, thing: &Thing, by: Point, picture: Area) {
        let Some(id) = self.id else { return };
        self.hold = Some(Hold { id, change: moved(thing, Grip::Move, by, false, picture), sent: None });
    }
    /// Another look, for as long as the hand is on the palette.
    pub fn dress(&mut self, look: Look) { if let Some(id) = self.id { self.hold = Some(Hold { id, change: Change::Look(look), sent: None }); } }
}
