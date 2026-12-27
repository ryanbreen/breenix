//! What Gus Kit's drawing remembers: taking a thing, moving and resizing it as it looks, and keeping it in a file.
#![allow(dead_code)]
extern crate alloc;
#[path = "../userspace/programs/src/guskit/canvas.rs"] mod canvas;
#[path = "../userspace/programs/src/guskit/files.rs"] mod files;
#[path = "../userspace/programs/src/guskit/scene.rs"] mod scene;
#[path = "fixtures/guskit_ops.rs"] mod ops;
use canvas::{shape::{Shape, Style}, textures::Paint, Canvas};
use libcollab::wire::{self, Area, Change, DrawOp, Point};
use ops::{pick, some_op, stroke, Dice};
use scene::{pack::LAYOUT, tiles::{self, Patch, Step, Tiles}, Drawing};
use std::{collections::BTreeMap, time::{Duration, Instant}};

/// A stroke as a hand draws one: up to 80 points, a few pixels apart, with a pen, a brush, or a texture.
fn scribble(dice: &mut Dice, (w, h): (usize, usize)) -> DrawOp {
    let mut at = (dice.next(w as u32) as i32, dice.next(h as u32) as i32);
    let mut way = (dice.next(13) as i32 - 6, dice.next(13) as i32 - 6);
    let points: Vec<_> = (0..20 + dice.next(60)).map(|_| {
        way = ((way.0 + dice.next(5) as i32 - 2).clamp(-7, 7), (way.1 + dice.next(5) as i32 - 2).clamp(-7, 7));
        at = ((at.0 + way.0).clamp(0, w as i32 - 1), (at.1 + way.1).clamp(0, h as i32 - 1));
        at
    }).collect();
    let paint = dice.paint();
    stroke([1, 5, 11, 22][dice.next(4) as usize], paint, &points)
}
/// The pixels of the drawing from its middle on.
fn seen(drawing: &Drawing, (w, h): (usize, usize)) -> Canvas { drawing.part(Area::new(0, 0, w as i32, h as i32)) }
fn color(drawing: &Drawing, x: i32, y: i32) -> [u8; 3] { drawing.part(Area::new(x, y, 1, 1)).color(0, 0) }
/// All that is drawn, with some of the paper round it.
fn round(drawing: &Drawing) -> Area { drawing.used().unwrap_or_default().wider(9) }
fn middle(mut times: Vec<Duration>) -> Duration { times.sort(); times[times.len() / 2] }

/// After 5,000 strokes, one more takes as long as on an empty drawing, and so does finding a thing; taking one of the
/// first in hand and pulling it goes at the frame rate; and all of it takes a few MiB. The bounds are far above what
/// each takes here, and far below what it would take if it went through all of them.
#[test]
fn a_drawing_of_5000_strokes_costs_what_an_empty_one_does() {
    let size = (1148, 654);
    let mut dice = Dice(41, true, (0, 0));
    let mut drawing = Drawing::default();
    let mut plain = Canvas::new(size.0, size.1);
    let (mut acts, mut alone) = (Vec::new(), Vec::new());
    for _ in 0..5000 {
        let op = scribble(&mut dice, size);
        let start = Instant::now();
        drawing.act_alone(&op);
        acts.push(start.elapsed());
        let start = Instant::now();
        flat(&mut plain, &op);
        alone.push(start.elapsed());
    }
    let (first, last) = (middle(acts[..500].to_vec()), middle(acts[4500..].to_vec()));
    let bytes = drawing.to_bytes();
    println!("a stroke: {first:?} among the first 500, {last:?} among the last, {:?} on pixels alone; {} KiB in a file", middle(alone), bytes.len() >> 10);
    assert!(last < first * 3 + Duration::from_micros(200), "{first:?}, then {last:?}");
    assert!(bytes.len() < 3 << 20);
    assert!(first_difference(&seen(&drawing, size), &plain).is_none());

    let looks: Vec<Duration> = (0..500).map(|_| { let at = dice.point(size); let start = Instant::now(); std::hint::black_box(pick(&drawing, at, 6)); start.elapsed() }).collect();
    let mut worst = Duration::ZERO;
    let mut steps = Vec::new();
    let mut view = View::new(Area::new(0, 0, size.0 as i32, size.1 as i32), 0);
    view.show(&drawing, Vec::new());
    for local in [1, 40, 900, 2500, 4990] {
        let id = wire::Id { peer: wire::BEFORE, local };
        let thing = drawing.thing(id).unwrap();
        let at = thing.place();
        for step in 0..60 {
            let change = if step < 30 { Change::Place { to: at.moved((step * 3, step)), shift: (step * 3, step) } } else { Change::Place { to: Area { w: at.w + step * 4, h: at.h + step * 2, ..at }, shift: (0, 0) } };
            let start = Instant::now();
            view.show(&drawing, vec![(id, thing.changed(&change).unwrap())]);
            let took = start.elapsed();
            if step == 0 { worst = worst.max(took); } else { steps.push(took); }
        }
    }
    let (look, slowest) = (middle(looks), *steps.iter().max().unwrap());
    let step = middle(steps);
    println!("to find a thing: {look:?}; to take one in hand: up to {worst:?}; a step of a drag: {step:?}, at most {slowest:?}");
    assert!(look < Duration::from_millis(1) && worst < Duration::from_millis(60) && step < Duration::from_millis(8));
    let start = Instant::now();
    let opened = Drawing::from_bytes(LAYOUT, &bytes, None).unwrap().0;
    println!("to open it: {:?}", start.elapsed());
    assert!(opened.state() == drawing.state());
}

/// At the most things that a drawing remembers, the lowest one becomes part of the ground: the picture stays the same,
/// pixel for pixel, and only that one is not taken any more. However much is drawn, the drawing gets no larger.
#[test]
fn past_the_limit_the_lowest_strokes_become_ground_and_no_pixel_changes() {
    let size = (300, 200);
    let mut dice = Dice(77, true, (0, 0));
    let mut drawing = Drawing::default();
    let mut plain = Canvas::new(size.0, size.1);
    let dot = |dice: &mut Dice| { let at = dice.point(size); let paint = dice.paint(); stroke(2, paint, &[at, (at.0 + 9, at.1 + 5)]) };
    // The first is a long one that shows: nothing covers it.
    let mark = stroke(4, Paint::plain([255, 0, 0]), &[(10, 10), (280, 190)]);
    drawing.act_alone(&mark);
    let first = wire::Id { peer: wire::BEFORE, local: 1 };
    assert_eq!(drawing.shows((10, 10), 0), Some(first));
    flat(&mut plain, &mark);
    for _ in 0..20_000 { let op = dot(&mut dice); drawing.act_alone(&op); flat(&mut plain, &op); }
    assert!(drawing.thing(first).is_none(), "it is ground");
    assert!(first_difference(&seen(&drawing, size), &plain).is_none());
    let kept = |drawing: &Drawing| (1..=30_000).filter(|&local| drawing.thing(wire::Id { peer: wire::BEFORE, local }).is_some()).count();
    let now = kept(&drawing);
    assert!((19_000..=20_000).contains(&now), "{now}");
    let bytes = drawing.to_bytes().len();
    for _ in 0..3000 { let op = dot(&mut dice); drawing.act_alone(&op); flat(&mut plain, &op); }
    assert!(first_difference(&seen(&drawing, size), &plain).is_none() && kept(&drawing) <= 20_000);
    assert!(drawing.to_bytes().len() < bytes + (128 << 10));
    // Long strokes reach the limit on memory first.
    let long: Vec<_> = (0..2000).map(|i| (i % 300, i / 10)).collect();
    for _ in 0..3000 { let op = stroke(1, dice.paint(), &long); drawing.act_alone(&op); flat(&mut plain, &op); }
    assert!(first_difference(&seen(&drawing, size), &plain).is_none());
    assert!(kept(&drawing) < 4000 && drawing.to_bytes().len() < 24 << 20);
}

fn differences(a: &Canvas, b: &Canvas) -> Vec<(usize, usize)> {
    let (w, h) = a.dimensions();
    (0..w * h).map(|i| (i % w, i / w)).filter(|&(x, y)| a.color(x, y) != b.color(x, y) || a.cell(y * w + x) != b.cell(y * w + x)).collect()
}
fn first_difference(a: &Canvas, b: &Canvas) -> Option<(usize, usize)> { differences(a, b).first().copied() }

/// A window that looks at a part of a drawing, by the texels of a level, and has only the pieces that it was given, and
/// the picture of what is in hand by its cells.
struct View { tiles: Tiles, area: Area, level: u8, shown: Canvas, pieces: Area, all: Canvas, picture: BTreeMap<Point, Canvas>, calls: usize, taken: usize, painted: usize }
/// The side of a cell of the picture.
const CELL: i32 = 32;
impl View {
    fn new(area: Area, level: u8) -> Self {
        let first = |at: i32| at.div_euclid(tiles::SIDE) * tiles::SIDE;
        let (x, y) = (first(area.x), first(area.y));
        let pieces = Area::new(x, y, first(area.x + area.w - 1) + tiles::SIDE - x, first(area.y + area.h - 1) + tiles::SIDE - y);
        let [shown, all] = [area, pieces].map(|a| Canvas::new(a.w as usize, a.h as usize));
        Self { tiles: Tiles::default(), area, level, shown, pieces, all, picture: BTreeMap::new(), calls: 0, taken: 0, painted: 0 }
    }
    /// The cells of the picture that are new.
    fn keep(&mut self, area: Area, from: &Canvas, at: Point) {
        for (x, y) in (0..area.h / CELL).flat_map(|y| (0..area.w / CELL).map(move |x| (x, y))) {
            let mut cell = Canvas::new(CELL as usize, CELL as usize);
            cell.copy(from, (at.0 - area.x - x * CELL, at.1 - area.y - y * CELL), &(0..CELL, 0..CELL));
            self.picture.insert((area.x / CELL + x, area.y / CELL + y), cell);
        }
    }
    fn keep_new(&mut self, patch: Patch) {
        let now = patch.now.unwrap_or_else(|| tiles::paper(self.tiles.base(), patch.area, self.level));
        self.keep(patch.area, &now, (patch.area.x, patch.area.y));
    }
    /// Texels that begin at a place, as far as they lie in an area.
    fn put(&mut self, from: &Canvas, (x, y): Point, area: Area) {
        for (to, of) in [(&mut self.all, self.pieces), (&mut self.shown, self.area)] {
            let on = area.shared(of).moved((-of.x, -of.y));
            if !on.is_empty() { to.copy(from, (x - of.x, y - of.y), &(on.x..on.x + on.w, on.y..on.y + on.h)); }
        }
    }
    fn show(&mut self, drawing: &Drawing, held: Vec<(wire::Id, scene::Thing)>) {
        let kept = self.tiles.show(drawing, held, self.level);
        if !kept.is_empty() || self.tiles.picture().is_none() { self.picture.clear(); }
        let a = self.pieces;
        for area in kept { let all = std::mem::replace(&mut self.all, Canvas::new(1, 1)); self.keep(area, &all, (a.x, a.y)); self.all = all; }
        for j in a.y.div_euclid(tiles::SIDE)..=(a.y + a.h - 1).div_euclid(tiles::SIDE) {
            for i in a.x.div_euclid(tiles::SIDE)..=(a.x + a.w - 1).div_euclid(tiles::SIDE) {
                // The picture is there first, and then a piece needs no more of it.
                let ahead = self.calls % 2 == 0;
                while let Some(patch) = Some((i, j)).filter(|_| ahead).and_then(|at| self.tiles.prepare(at)) { self.calls += 1; self.keep_new(patch); }
                while let Some(step) = self.tiles.make((i, j)) {
                    assert!(!ahead || !matches!(step, Step::Picture(_)), "a piece of the picture was missing");
                    self.calls += 1;
                    let patch = match step {
                        Step::Paint(patch) => { self.painted += usize::from(patch.now.is_some()); patch }
                        Step::Picture(patch) => { self.keep_new(patch); continue; }
                        Step::Take(area, (x, y)) => {
                            self.taken += 1;
                            for cell in (y.div_euclid(CELL)..=(y + area.h - 1).div_euclid(CELL)).flat_map(|j| (x.div_euclid(CELL)..=(x + area.w - 1).div_euclid(CELL)).map(move |i| (i, j))) {
                                let at = (cell.0 * CELL - x + area.x, cell.1 * CELL - y + area.y);
                                let cell = self.picture.remove(&cell).unwrap();
                                self.put(&cell, at, area);
                                self.picture.insert(((at.0 + x - area.x) / CELL, (at.1 + y - area.y) / CELL), cell);
                            }
                            continue;
                        }
                    };
                    let now = patch.now.unwrap_or_else(|| tiles::paper(self.tiles.base(), patch.area, self.level));
                    if let Some(before) = patch.before {
                        let mut there = Canvas::new(patch.area.w as usize, patch.area.h as usize);
                        there.copy(&self.all, (a.x - patch.area.x, a.y - patch.area.y), &(0..patch.area.w, 0..patch.area.h));
                        assert!(first_difference(&there, &before).is_none(), "what a piece says was there is not");
                    }
                    self.put(&now, (patch.area.x, patch.area.y), patch.area);
                }
            }
        }
    }
}
fn whole(thing: &scene::Thing) -> Vec<scene::Layer> { thing.layers(&scene::within(thing.bounds())) }

/// What is in hand shows as it will be on the drawing once it is let go, in its place in the order, whatever was drawn
/// meanwhile; and a window that is told of each change shows what one does that opens now, at true size and from far off.
#[test]
fn a_thing_in_hand_shows_as_it_will_be() {
    let size = (120, 90);
    for seed in 0..120 {
        let mut dice = Dice(seed * 13 + 5, seed % 2 == 0, (0, 0));
        let mut drawing = Drawing::default();
        for _ in 0..14 { let op = some_op(&mut dice, size, &drawing); drawing.act_alone(&op); }
        let mut views = [View::new(Area::new(-300, -40, 420, 330), 0), View::new(Area::new(-20, -20, 60, 60), (1 + seed % 3) as u8)];
        let Some(id) = pick(&drawing, (60, 45), 30).or_else(|| pick(&drawing, (30, 20), 30)) else { continue };
        for step in 0..12 {
            // Somebody else draws while it is in hand.
            if step % 5 == 4 { let op = some_op(&mut dice, size, &drawing); drawing.act_alone(&op); }
            let Some(thing) = drawing.thing(id).cloned() else { break };
            let by = (dice.next(40) as i32 - 20, dice.next(40) as i32 - 20);
            let (at, shift) = (thing.place(), thing.shift());
            let change = if step % 2 == 0 { Change::Place { to: at.moved(by), shift: (shift.0 + by.0, shift.1 + by.1) } } else { Change::Place { to: Area { w: (at.w + by.0).max(1), h: (at.h + by.1).max(1), ..at }, shift } };
            let Some(now) = thing.changed(&change) else { continue };
            let mut done = drawing.clone();
            done.act_alone(&DrawOp::Change { thing: id, change });
            for view in &mut views {
                view.show(&drawing, vec![(id, now.clone())]);
                let mut fresh = View::new(view.area, view.level);
                fresh.show(&done, Vec::new());
                assert_eq!(first_difference(&view.shown, &fresh.shown), None, "seed {seed}, step {step}, level {}", view.level);
                if view.level == 0 { assert_eq!(first_difference(&view.shown, &done.part(view.area)), None, "seed {seed}, step {step}"); }
            }
        }
        for view in &mut views {
            view.show(&drawing, Vec::new());
            let mut fresh = View::new(view.area, view.level);
            fresh.show(&drawing, Vec::new());
            assert_eq!(first_difference(&view.shown, &fresh.shown), None, "seed {seed}, let go");
            // Nothing is made again for a drawing that is the same, by its things and not by where they are kept.
            let calls = view.calls;
            view.show(&again(&drawing), Vec::new());
            assert!(view.calls == calls || drawing.is_empty(), "seed {seed}: {} pieces for nothing", view.calls - calls);
        }
    }
}
/// A text of a few large letters, as levels: bars and slopes with soft edges, and gaps between them.
fn letters(dice: &mut Dice, area: Area, paint: Paint) -> DrawOp {
    let slope = 3 + dice.next(5) as i32;
    let levels: Vec<u8> = (0..area.h).flat_map(|y| (0..area.w).map(move |x| match (x * 4 + y * 16 / slope) % 97 { n @ 0..15 => n as u8, 15..40 => 15, n @ 40..55 => 55 - n as u8, _ => 0 })).collect();
    DrawOp::Letters { gesture: 1, part: 0, paint: paint.into(), area, coverage: libcollab::coverage::pack(&levels).into() }
}
/// A text that is moved keeps its pixels, and one that is resized is scaled as it shows: over and under other things, on
/// plain paper and past the edges of the window, plain, with slime, and with lava, and at true size and from far off, it
/// shows in each step what one does that opens the drawing then, and so once it is let go.
#[test]
fn a_text_in_hand_shows_as_it_will_be() {
    let mut taken = [0; 4];
    for seed in 0..24 {
        let mut dice = Dice(seed * 31 + 7, true, (0, 0));
        let level = (seed % 4) as u8;
        let texture = [0, 10, 9][seed as usize / 4 % 3];
        let mut drawing = Drawing::default();
        let other = |dice: &mut Dice, drawing: &mut Drawing, n: i32| for _ in 0..n {
            let at = (dice.next(500) as i32 - 100, dice.next(300) as i32 - 60);
            let op = if dice.next(2) == 0 { stroke(9, dice.paint(), &[at, (at.0 + 60, at.1 + 25)]) } else { ops::shape(3, 1, None, Some(dice.paint()), &[at, (at.0 + 50, at.1 + 40)]) };
            drawing.act_alone(&op);
        };
        let several = if seed % 3 == 0 { 0 } else { 2 };
        other(&mut dice, &mut drawing, several);
        let id = wire::Id { peer: wire::BEFORE, local: several as u32 + 1 };
        let area = Area::new(-40, -20, 300 + dice.next(90) as i32, 120 + dice.next(40) as i32);
        drawing.act_alone(&letters(&mut dice, area, Paint { texture, color: [40, 90, 210] }));
        assert!(drawing.thing(id).is_some_and(|thing| thing.place().w > 200), "seed {seed}");
        other(&mut dice, &mut drawing, several);
        let mut view = View::new(Area::new(-130, -90, 700, 460), level);
        view.show(&drawing, Vec::new());
        for drag in 0..3 {
            let start = drawing.thing(id).unwrap().clone();
            let (at, mut last) = (start.place(), None);
            let mut by = (0, 0);
            for step in 0..7 {
                by = (by.0 + dice.next(90) as i32 - 45, by.1 + dice.next(70) as i32 - 35);
                // By whole texels too, as it goes while it moves.
                if step % 2 == 0 { by = (by.0 >> level << level, by.1 >> level << level); }
                let to = if drag == 1 { Area { w: (at.w + 4 * by.0).max(9), h: (at.h + 3 * by.1).max(9), ..at } } else { at.moved(by) };
                let change = Change::Place { to, shift: if drag == 1 { start.shift() } else { (start.shift().0 + by.0, start.shift().1 + by.1) } };
                let Some(now) = start.changed(&change) else { continue };
                let mut done = drawing.clone();
                done.act_alone(&DrawOp::Change { thing: id, change: change.clone() });
                // A card with little room forgets some of the picture.
                if step == 4 { view.tiles.retain_picture(|at| (at.0 + at.1) % 2 == 0); }
                let painted = view.painted;
                view.show(&drawing, vec![(id, now)]);
                assert!(several > 0 || drag == 1 || step % 2 == 1 && level > 0 || view.painted == painted, "seed {seed}, drag {drag}, step {step}, level {level}: a move painted letters again");
                let mut fresh = View::new(view.area, level);
                fresh.show(&done, Vec::new());
                assert_eq!(first_difference(&view.shown, &fresh.shown), None, "seed {seed}, drag {drag}, step {step}, level {level}");
                if level == 0 { assert_eq!(first_difference(&view.shown, &done.part(view.area)), None, "seed {seed}, drag {drag}, step {step}"); }
                last = Some((change, done));
            }
            let (change, done) = last.unwrap();
            drawing.act_alone(&DrawOp::Change { thing: id, change });
            let calls = view.calls;
            view.show(&drawing, Vec::new());
            let mut fresh = View::new(view.area, level);
            fresh.show(&again(&done), Vec::new());
            assert_eq!(first_difference(&view.shown, &fresh.shown), None, "seed {seed}, let go");
            assert!(view.calls == calls || several > 0, "seed {seed}: {} pieces for letting go", view.calls - calls);
        }
        taken[usize::from(level)] += view.taken;
    }
    assert!(taken.iter().all(|&n| n > 50), "the picture was hardly used: {taken:?}");
}
/// Any part of scaled letters is what the letters come to pixel by pixel: the mean of some places in each new pixel, each
/// between the old pixels round it, and as sharp as before when it grows. Letters that say that they do not reach a part
/// cover none of it.
#[test]
fn a_part_of_scaled_letters_is_that_part_of_the_whole() {
    use scene::written::{self, Part};
    let mut dice = Dice(3, true, (0, 0));
    for _ in 0..300 {
        let from = Area::new(dice.next(40) as i32 - 20, dice.next(40) as i32 - 20, 1 + dice.next(150) as i32, 1 + dice.next(60) as i32);
        let runs = 1 + dice.next(40);
        let levels: Vec<u8> = { let mut level = 0; (0..from.w * from.h).map(|_| { if dice.next(runs) == 0 { level = [0, 0, 15, dice.next(16) as u8][dice.next(4) as usize]; } level }).collect() };
        // In parts one under the other, as a large text comes.
        let cut = dice.next(from.h as u32 + 1) as i32;
        let (upper, lower) = levels.split_at((cut * from.w) as usize);
        let parts: Vec<Part> = [(Area::new(from.x, from.y, from.w, cut), upper), (Area::new(from.x, from.y + cut, from.w, from.h - cut), lower)].into_iter()
            .filter(|(area, _)| area.h > 0).map(|(area, levels)| Part::new(area, libcollab::coverage::pack(levels).into())).collect();
        let to = Area::new(dice.next(40) as i32 - 20, dice.next(40) as i32 - 20, 1 + dice.next(260) as i32, 1 + dice.next(120) as i32);
        let old = |x: i64, y: i64| i64::from(levels[(y.min(i64::from(from.h) - 1) * i64::from(from.w) + x.min(i64::from(from.w) - 1)) as usize]);
        let places = |at: i32, old: i32, new: i32| {
            let (at, old, new) = (i64::from(at), i64::from(old), i64::from(new));
            let many = ((old + new - 1) / new).clamp(1, 16);
            (0..many).map(move |n| ((2 * (at * many + n) + 1) * old * 128 / (new * many) - 128).clamp(0, (old - 1) * 256))
        };
        let grows = (i64::from(to.w) * 256 / i64::from(from.w)).max(i64::from(to.h) * 256 / i64::from(from.h)).max(256);
        let part = Area::new(to.x + dice.next(to.w as u32) as i32, to.y + dice.next(to.h as u32) as i32, 1 + dice.next(90) as i32, 1 + dice.next(90) as i32).shared(to);
        let scaled = written::scaled(&parts, from, to, part);
        assert_eq!(scaled.len(), (part.w * part.h) as usize);
        for (i, level) in scaled.iter().enumerate() {
            let (x, y) = (part.x - to.x + i as i32 % part.w, part.y - to.y + i as i32 / part.w);
            let (mut sum, mut all) = (0, 0);
            for down in places(y, from.h, to.h) { for across in places(x, from.w, to.w) {
                let (i, j, u, v) = (across >> 8, down >> 8, across & 255, down & 255);
                let line = |j: i64| old(i, j) * (256 - u) + old(i + 1, j) * u;
                (sum, all) = (sum + line(j) * (256 - v) + line(j + 1) * v, all + 1);
            } }
            let half = 15 * 32768;
            let level_there = (((sum / all - half) * grows / 256 + half + 32768) >> 16).clamp(0, 15);
            assert_eq!(i64::from(*level), level_there, "{from:?} to {to:?} at {x}, {y}");
        }
        assert!(written::reach(&parts, from, to, part) || scaled.iter().all(|&level| level == 0));
    }
}
/// The system's memory, with the most bytes that each thread asked for at once.
struct Asked;
thread_local! { static MOST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
fn asks(layout: std::alloc::Layout) -> std::alloc::Layout { let _ = MOST.try_with(|most| most.set(most.get().max(layout.size()))); layout }
// SAFETY: every call goes to the system's allocator as it came.
unsafe impl std::alloc::GlobalAlloc for Asked {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 { std::alloc::System.alloc(asks(layout)) }
    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 { std::alloc::System.alloc_zeroed(asks(layout)) }
    unsafe fn dealloc(&self, at: *mut u8, layout: std::alloc::Layout) { std::alloc::System.dealloc(at, layout) }
}
#[global_allocator]
static ASKED: Asked = Asked;
/// Two blocks of letters with far more bare room between them than any memory holds, made as small as a stamp: each shows
/// in its corner, nothing else does, and no memory goes to the room between them.
#[test]
fn letters_that_lie_far_apart_shrink_without_the_room_between_them() {
    for (far, shows) in [(40_000, true), (16_000_000, false)] {
        let block = |part, at| DrawOp::Letters { gesture: 1, part, paint: Paint::plain([0; 3]).into(), area: Area::new(at, at, 1000, 1000), coverage: libcollab::coverage::pack(&vec![15; 1_000_000]).into() };
        let mut drawing = Drawing::default();
        for op in [block(0, 0), block(1, far - 1000)] { drawing.act_alone(&op); }
        let id = wire::Id { peer: wire::BEFORE, local: 1 };
        assert_eq!(drawing.thing(id).unwrap().place(), Area::new(0, 0, far, far));
        drawing.act_alone(&ops::place(id, Area::new(0, 0, 64, 64), (0, 0)));
        MOST.set(0);
        let small = drawing.part(Area::new(0, 0, 64, 64));
        assert!(MOST.get() <= 4 << 20, "{} bytes for {far} pixels", MOST.get());
        let dark: Vec<Point> = (0..64 * 64).map(|i| (i % 64, i / 64)).filter(|&(x, y)| small.color(x as usize, y as usize) != [255; 3]).collect();
        // Of the second pixel a part is letters. From farther off, no place that a pixel looks at has any.
        assert_eq!(dark, if shows { vec![(0, 0), (1, 0), (0, 1), (1, 1), (62, 62), (63, 62), (62, 63), (63, 63)] } else { Vec::new() });
        if shows { assert_eq!((small.color(0, 0), small.color(63, 63)), ([0; 3], [0; 3])); }
    }
}
/// What was poured into the opening of a letter is there in every size while a hand resizes it, also where a part of the
/// window has nothing of the letter itself.
#[test]
fn a_fill_inside_a_letter_shows_while_it_is_resized() {
    let ring: Vec<u8> = (0..200 * 200).map(|i| (i % 200, i / 200)).map(|(x, y): (i32, i32)| if x.min(y).min(199 - x).min(199 - y) < 20 { 15 } else { 0 }).collect();
    let mut drawing = Drawing::default();
    drawing.act_alone(&DrawOp::Letters { gesture: 1, part: 0, paint: Paint::plain([0; 3]).into(), area: Area::new(0, 0, 200, 200), coverage: libcollab::coverage::pack(&ring).into() });
    drawing.act_alone(&ops::fill((100, 100), Paint::plain([200, 0, 0])));
    let id = drawing.shows((100, 100), 0).expect("the fill is the letter's");
    for level in 0..3 {
        let mut view = View::new(Area::new(-20, -20, 400, 400), level);
        view.show(&drawing, Vec::new());
        for side in [230, 330, 150] {
            let change = Change::Place { to: Area::new(0, 0, side, side), shift: (0, 0) };
            view.show(&drawing, vec![(id, drawing.thing(id).unwrap().changed(&change).unwrap())]);
            let mut done = drawing.clone();
            done.act_alone(&DrawOp::Change { thing: id, change });
            let mut fresh = View::new(view.area, level);
            fresh.show(&done, Vec::new());
            assert_eq!(first_difference(&view.shown, &fresh.shown), None, "{side}, level {level}");
            let middle = (side / 2 >> level) as usize + 20;
            assert_eq!(view.shown.color(middle, middle), [200, 0, 0], "{side}, level {level}");
        }
    }
}
/// From far off a line one pixel wide stays a line without a gap that shows clearly, wherever it runs, and a pattern is
/// calm: its mean color.
#[test]
fn a_thin_line_and_a_pattern_from_far_off() {
    let ink = Paint::plain([0; 3]);
    let bricks = Paint { texture: 4, color: [180, 60, 40] };
    for level in 1..=tiles::LEVELS {
        for shift in 0..16 {
            let mut drawing = Drawing::default();
            drawing.act_alone(&stroke(1, ink, &[(shift, 0), (shift, 1600)]));
            drawing.act_alone(&stroke(1, ink, &[(200, shift), (1600, 700 + shift)]));
            let mut view = View::new(Area::new(0, 0, 1600 >> level, 1600 >> level), level);
            view.show(&drawing, Vec::new());
            for y in 0..1600 >> level {
                let darkest = |columns: std::ops::Range<i32>| columns.map(|x| view.shown.color(x as usize, y as usize)[0]).min().unwrap();
                assert!(darkest(0..(16 >> level) + 1) <= 128, "level {level}, shift {shift}, row {y}");
            }
            for x in (200 >> level) + 1..(1600 >> level) - 1 {
                let darkest = (0..1600 >> level).map(|y| view.shown.color(x as usize, y as usize)[0]).min().unwrap();
                assert!(darkest <= 128, "level {level}, shift {shift}, column {x}: {darkest}");
            }
        }
        let mut drawing = Drawing::default();
        drawing.act_alone(&ops::shape(3, 1, None, Some(bricks), &[(0, 0), (1599, 1599)]));
        let mut view = View::new(Area::new(4, 4, 90, 90), level);
        view.show(&drawing, Vec::new());
        let mean = bricks.mean();
        let far = (0..90 * 90).map(|i| { let c = view.shown.color(i % 90, i / 90); (0..3).map(|n| c[n].abs_diff(mean[n])).max().unwrap() }).max().unwrap();
        assert!(level < 3 || far <= 2, "level {level}: {far} from the mean");
    }
}

/// The drawing on pixels alone, with some room round it: where an operation reaches that room's edge, the paper goes on
/// for ever. An independent, slow way to the same picture.
struct Flat { canvas: Canvas, bare: Vec<bool>, base: Paint }
const ROOM: i32 = 170;
impl Flat {
    fn new((w, h): (usize, usize)) -> Self {
        let size = (w + 2 * ROOM as usize, h + 2 * ROOM as usize);
        Self { canvas: Canvas::new(size.0, size.1), bare: vec![true; size.0 * size.1], base: Paint::plain([255; 3]) }
    }
    fn rows(&mut self, rows: &[canvas::shape::Row], paint: Paint, bare: bool) {
        let (w, h) = self.canvas.dimensions();
        self.canvas.paint_rows((-ROOM, -ROOM), rows, paint, (0, 0));
        for (y, x) in rows { for x in x.clone() { let (x, y) = (x + ROOM, y + ROOM); if x >= 0 && y >= 0 && x < w as i32 && y < h as i32 { self.bare[y as usize * w + x as usize] = bare; } } }
    }
    /// Colors differ in the tests that use this, because a press on crayon in an area of its color takes the crayon, which
    /// the pixels alone do not say, and letters have hard edges, because soft ones follow the ground when that is filled.
    fn act(&mut self, op: &DrawOp) {
        let (w, h) = self.canvas.dimensions();
        let within = (-ROOM..w as i32 - ROOM, -ROOM..h as i32 - ROOM);
        let paint = |p: &Option<wire::Paint>| p.map(Paint::from);
        match op {
            DrawOp::Stroke { tool: 6, look, points, .. } => { let rows = canvas::shape::stroke(points, look.width.into(), Paint::plain([0; 3]), &within); self.rows(&rows, self.base, true); }
            DrawOp::Stroke { look, points, .. } => { let paint = paint(&look.line).unwrap(); let rows = canvas::shape::stroke(points, look.width.into(), paint, &within); self.rows(&rows, paint, false); }
            DrawOp::Shape { tool, look, points, .. } => {
                let both = look.line.is_some() && look.inside.is_some();
                for (style, ink) in [(if both { Style::Both } else { Style::Filled }, &look.inside), (Style::Outline, &look.line)] {
                    let Some(paint) = paint(ink).filter(|_| *tool != 2 || style == Style::Outline) else { continue };
                    // The line of a shape with both comes after, in its own paint.
                    let (paint, rows) = Shape::new(usize::from(*tool), style, look.width.into(), points).layers(paint, &within).remove(0);
                    self.rows(&rows, paint, false);
                }
            }
            DrawOp::Fill { at, paint, .. } => { let (region, open) = self.region(*at, (*paint).into()); if open { self.base = (*paint).into(); } self.rows(&region, (*paint).into(), open); }
            DrawOp::Letters { paint, area, coverage, .. } => {
                let mut i = 0;
                for (level, n) in libcollab::coverage::runs(coverage) { for _ in 0..n { if level > 0 { let at = (area.x + i % area.w, area.y + i / area.w); self.rows(&[(at.1, at.0..at.0 + 1)], (*paint).into(), false); } i += 1; } }
            }
            _ => unreachable!(),
        }
    }
    /// What a fill there colors, and whether that is the paper itself: all of it that is bare.
    fn region(&self, at: Point, paint: Paint) -> (Vec<canvas::shape::Row>, bool) {
        let (w, h) = self.canvas.dimensions();
        let start = ((at.1 + ROOM) as usize) * w + (at.0 + ROOM) as usize;
        let now = self.canvas.seen((-ROOM, -ROOM), at);
        if Canvas::is_filled(paint, now) { return (Vec::new(), false); }
        let is = |i: usize| self.canvas.cell(i).0 == now.1 && self.canvas.color(i % w, i / w) == now.0.fill((i % w) as i32 - ROOM, (i / w) as i32 - ROOM);
        let mut there = vec![false; w * h];
        let mut next = vec![start];
        let mut open = false;
        there[start] = true;
        while let Some(i) = next.pop() {
            let (x, y) = (i % w, i / w);
            if x == 0 || y == 0 || x == w - 1 || y == h - 1 { open = true; break; }
            for n in [i - 1, i + 1, i - w, i + w] { if !there[n] && is(n) { there[n] = true; next.push(n); } }
        }
        let which = if open { &self.bare } else { &there };
        ((0..w * h).filter(|&i| which[i]).map(|i| ((i / w) as i32 - ROOM, (i % w) as i32 - ROOM..(i % w) as i32 - ROOM + 1)).collect(), open)
    }
}
fn flat(canvas: &mut Canvas, op: &DrawOp) {
    let DrawOp::Stroke { look, points, .. } = op else { unreachable!() };
    canvas.stroke(points, look.width.into(), look.line.unwrap().into());
}
#[test]
fn drawing_looks_as_it_did_on_the_canvas_alone() { looks_as_on_a_canvas(); }
/// The same when every fill goes by rows, as one of a very large region does.
#[test]
fn a_fill_by_rows_looks_as_one_by_pixels() { scene::LIMIT.set(0); looks_as_on_a_canvas(); }
fn looks_as_on_a_canvas() {
    let size = (90, 70);
    let (mut fills, mut papers) = (0, 0);
    for seed in 0..200 {
        let mut dice = Dice(seed, true, (0, 0));
        let mut specks = false;
        let (mut drawing, mut flat) = (Drawing::default(), Flat::new(size));
        for step in 0..25 {
            let op = some_op(&mut dice, size, &drawing);
            if matches!(op, DrawOp::Change { .. }) { continue; }
            // A fill on crayon fills the bare specks at its edge too, and leaves what was erased. On a texture it goes by
            // the thing's paint, which the pixels alone can hide.
            let other = |at: Point| flat.canvas.seen((-ROOM, -ROOM), at).0.leaves_specks() || drawing.shows(at, 0).and_then(|id| drawing.thing(id)).and_then(|thing| thing.layers(&(at.0..at.0 + 1, at.1..at.1 + 1)).pop())
                .is_some_and(|layer| match layer { scene::Layer::Rows { paint, .. } | scene::Layer::Levels { paint, .. } => paint.solid().is_none() && paint != flat.canvas.seen((-ROOM, -ROOM), at).0, _ => false });
            if matches!(op, DrawOp::Fill { at, .. } if specks || other(at)) { continue; }
            // What fills a shape shows through the specks of a crayon line round it, where the pixels alone leave it bare.
            specks |= matches!(&op, DrawOp::Stroke { look, .. } | DrawOp::Shape { look, .. } if look.line.is_some_and(|paint| Paint::from(paint).leaves_specks()));
            let base = flat.base;
            flat.act(&op);
            drawing.act_alone(&op);
            if matches!(op, DrawOp::Fill { .. }) { fills += 1; papers += usize::from(flat.base != base); }
            assert_eq!(Paint::from(wire::Paint::from(drawing.base())), flat.base, "seed {seed}, step {step}, {op:?}");
            let other = differences(&seen(&drawing, size), &{ let mut part = Canvas::new(size.0, size.1); part.copy(&flat.canvas, (-ROOM, -ROOM), &(0..size.0 as i32, 0..size.1 as i32)); part });
            assert!(other.is_empty(), "seed {seed}, step {step}, {op:?}: {other:?}");
        }
    }
    assert!(papers > 50 && fills > papers + 50, "{fills} fills, {papers} of the paper");
}
/// The drawing that somebody gets who opens or joins: all of it, or the test stops.
fn again(drawing: &Drawing) -> Drawing {
    let bytes = drawing.to_bytes();
    let same = Drawing::from_bytes(LAYOUT, &bytes, None).expect("its own bytes").0;
    let all = round(drawing);
    if i64::from(all.w) * i64::from(all.h) < 1 << 19 { assert_eq!(first_difference(&same.part(all), &drawing.part(all)), None); }
    assert_eq!(same.used(), drawing.used());
    assert!(same.to_bytes() == bytes && same.state() == drawing.state());
    same
}
/// Whatever width a template gives a line, and however large a circle is on the largest pictures, it comes back.
#[test]
fn the_widest_line_and_the_largest_circle_come_back() {
    let (red, blue) = (Paint::plain([200, 0, 0]), Paint::plain([0, 0, 200]));
    for (size, width) in [((1000, 600), 110), ((60, 40), 255), ((4096, 1024), 100), ((1024, 4096), 255)] {
        let end = (size.0 as i32 - 1, size.1 as i32 - 1);
        let mut drawing = Drawing::default();
        let mut wide = ops::look(width, Some(red), Some(blue));
        wide.edge = Some((width, blue.into()));
        for op in [stroke(width, red, &[(3, 5), end]), DrawOp::Shape { gesture: 1, tool: 9, look: wide, points: [(0, 0), end, (0, end.1)].into() }, ops::shape(4, width, Some(red), Some(blue), &[(0, 0), end])] { drawing.act_alone(&op); }
        if size.0 < 4000 && size.1 < 4000 { assert_eq!(saved(&drawing).to_bytes(), drawing.to_bytes(), "{size:?}"); }
        again(&drawing);
    }
}
/// What was erased from a level or an upright line stays erased when that gets longer or shorter: only half of a thick
/// one lies in the box round its two points, which is one pixel high.
#[test]
fn a_longer_line_keeps_what_was_erased_from_its_thickness() {
    let red = Paint::plain([200, 0, 0]);
    for upright in [false, true] {
        let turn = |(x, y): Point| if upright { (y, x) } else { (x, y) };
        let mut drawing = Drawing::default();
        drawing.act_alone(&ops::shape(2, 21, Some(red), None, &[turn((40, 100)), turn((99, 100))]));
        drawing.act_alone(&ops::erase(7, &[turn((60, 92)), turn((80, 92))]));
        drawing.act_alone(&ops::erase(3, &[turn((70, 108)), turn((70, 108))]));
        let id = drawing.shows(turn((45, 100)), 0).unwrap();
        // Which pixels across the line are bare, at a place along it.
        let bare = |drawing: &Drawing, x: i32| (85..116).map(|y| { let (x, y) = turn((x, y)); color(drawing, x, y) == [255; 3] }).collect::<Vec<_>>();
        let before = bare(&drawing, 70);
        assert_eq!(before.iter().filter(|b| **b).count(), 10 + 7 - 1 + 3);
        for long in [119, 40] {
            let (at, to) = (turn((40, 100)), turn((long, 1)));
            drawing.act_alone(&ops::place(id, Area::new(at.0, at.1, to.0, to.1), (0, 0)));
            assert_eq!(bare(&drawing, 40 + (30 * (long - 1) + 29) / 59), before, "{long} pixels long, upright: {upright}");
        }
    }
    // One that is pressed flat keeps it too.
    let mut drawing = Drawing::default();
    drawing.act_alone(&ops::shape(2, 9, Some(red), None, &[(20, 20), (99, 79)]));
    drawing.act_alone(&ops::erase(41, &[(80, 20), (80, 79)]));
    let id = drawing.shows((30, 28), 2).unwrap();
    drawing.act_alone(&ops::place(id, Area::new(20, 50, 80, 1), (0, 0)));
    for y in 44..57 { assert_eq!(color(&drawing, 80, y), [255; 3], "{y}"); }
    assert_eq!(color(&drawing, 30, 50), [200, 0, 0]);
}
/// A fill in a loop of the widest pen goes to the middle of its line, once for each pixel of it. It took memory for
/// each way there is to a pixel, which is all that there is where the sides are slanted.
#[test]
fn a_fill_in_a_loop_of_the_widest_pen_takes_no_more_than_its_pixels() {
    let slime = Paint { texture: 10, color: [40, 200, 60] };
    let mut drawing = Drawing::default();
    drawing.act_alone(&stroke(100, Paint::plain([20, 20, 200]), &[(350, 60), (640, 350), (350, 640), (60, 350), (350, 60)]));
    drawing.act_alone(&ops::fill((350, 350), slime));
    let id = drawing.shows((350, 350), 0).unwrap();
    let layers = whole(drawing.thing(id).unwrap());
    let [scene::Layer::Rows { rows, .. }, scene::Layer::Rows { .. }] = &layers[..] else { panic!("{} layers", layers.len()) };
    // The line's inner side has its corners at 131 and 570 there, and the paint goes 50 steps under it.
    let row = &rows.iter().find(|row| row.0 == 350).unwrap().1;
    assert!((80..=82).contains(&row.start) && (620..=622).contains(&row.end), "{row:?}");
    drawing.act_alone(&ops::place(id, drawing.thing(id).unwrap().place().moved((5, 5)), (5, 5)));
    again(&drawing);
}
/// A dot is as large as its pen, also when that is chosen later, for whoever opens the drawing or joins it.
#[test]
fn a_dot_with_another_width_is_the_same_for_who_opens_it() {
    let red = Paint::plain([200, 0, 0]);
    let wider = |drawing: &Drawing, id, width| DrawOp::Change { thing: id, change: Change::Look(wire::Look { width, ..drawing.thing(id).unwrap().look() }) };
    let mut drawing = Drawing::default();
    drawing.act_alone(&stroke(5, red, &[(40, 40)]));
    let id = drawing.shows((40, 40), 0).unwrap();
    drawing.act_alone(&wider(&drawing, id, 21));
    let mut drawn = Drawing::default();
    drawn.act_alone(&stroke(21, red, &[(40, 40)]));
    assert!(drawing.part(round(&drawn)).same(&drawn.part(round(&drawn))) && drawing.used() == drawn.used());
    again(&drawing);
    // Moved, with a part erased that stays where it is, and then in another size, which the pen's no longer changes.
    let place = |drawing: &Drawing| drawing.thing(id).unwrap().place();
    drawing.act_alone(&ops::place(id, place(&drawing).moved((10, 5)), (10, 5)));
    drawing.act_alone(&ops::erase(3, &[(45, 45)]));
    drawing.act_alone(&wider(&drawing, id, 12));
    assert!(color(&drawing, 45, 45) == [255; 3] && color(&drawing, 50, 45) == [200, 0, 0] && place(&drawing).w == 12);
    again(&drawing);
    drawing.act_alone(&ops::place(id, Area { w: 30, h: 20, ..place(&drawing) }, (10, 5)));
    let before = drawing.part(Area::new(0, 0, 100, 80));
    drawing.act_alone(&wider(&drawing, id, 40));
    assert!(drawing.part(Area::new(0, 0, 100, 80)).same(&before) && place(&drawing).w == 30);
    again(&drawing);
}
/// A stroke and a text can take several operations. What comes of one that somebody removed meanwhile is nothing, and
/// what comes of one that was erased is one thing.
#[test]
fn the_rest_of_a_removed_thing_does_not_come_back() {
    let red: wire::Paint = Paint::plain([200, 0, 0]).into();
    let id = |peer, local| wire::Id { peer, local };
    let pen = |part: u32| DrawOp::Stroke { gesture: 1, part, tool: 1, look: ops::look(5, Some(red.into()), None), points: [(10 + 20 * part as i32, 20), (28 + 20 * part as i32, 20)].into() };
    let text = |part: u32| DrawOp::Letters { gesture: 1, part, paint: red, area: Area::new(10 + 20 * part as i32, 20, 20, 9), coverage: libcollab::coverage::pack(&[15; 180]).into() };
    for op in [&pen as &dyn Fn(u32) -> DrawOp, &text] {
        let remove = |drawing: &mut Drawing| drawing.act(id(2, 1), &DrawOp::Change { thing: id(1, 1), change: Change::Remove });
        let mut drawing = Drawing::default();
        drawing.act(id(1, 1), &op(0));
        remove(&mut drawing);
        for part in [1, 2] { drawing.act(id(1, 1 + part), &op(part)); }
        assert!(drawing.is_empty(), "a part of it is back");
        drawing.act(id(1, 9), &op(0));
        assert_eq!(drawing.shows((15, 20), 0), Some(id(1, 9)), "the next one is another thing");
        let mut drawing = Drawing::default();
        drawing.act(id(1, 1), &op(0));
        drawing.act(id(2, 1), &ops::erase(40, &[(0, 20), (32, 20)]));
        assert!(drawing.is_empty());
        for part in [1, 2] { drawing.act(id(1, 1 + part), &op(part)); }
        assert_eq!((drawing.shows((45, 20), 0), drawing.shows((65, 20), 0)), (Some(id(1, 1)), Some(id(1, 1))));
        remove(&mut drawing);
        assert!(drawing.is_empty());
    }
}
/// What a thing paints in a window is what all of it has there, for a text in every size too.
#[test]
fn a_window_shows_the_part_of_the_whole() {
    let mut dice = Dice(5, false, (0, 0));
    let size = (120, 90);
    for seed in 0..60 {
        let mut drawing = Drawing::default();
        let id = wire::Id { peer: wire::BEFORE, local: 1 };
        // A text of two parts, one lower than the other.
        for part in 0..2 {
            let (w, h) = (4 + dice.next(20) as i32, 3 + dice.next(12) as i32);
            let levels: Vec<u8> = (0..w * h).map(|_| [0, 0, 15, 15, 7, 3][dice.next(6) as usize]).collect();
            drawing.act_alone(&DrawOp::Letters { gesture: 1, part, paint: dice.paint().into(), area: Area::new(20 + part as i32 * 15, 30 + part as i32 * 6, w, h), coverage: libcollab::coverage::pack(&levels).into() });
        }
        let place = drawing.thing(id).unwrap().place();
        if seed % 5 != 0 { drawing.act_alone(&ops::place(id, Area::new(place.x - 9, place.y - 7, 1 + dice.next(100) as i32, 1 + dice.next(70) as i32), (3, 4))); }
        if seed % 7 == 0 { drawing.act_alone(&ops::erase(5, &[(10, 10), (60, 60)])); }
        let Some(thing) = drawing.thing(id) else { continue };
        let levels = |layers: Vec<scene::Layer>| {
            let mut all = std::collections::BTreeMap::new();
            for layer in layers { if let scene::Layer::Levels { area, levels, .. } = layer { for (i, level) in levels.into_iter().enumerate().filter(|(_, l)| *l > 0) { all.insert((area.x + i as i32 % area.w, area.y + i as i32 / area.w), level); } } }
            all
        };
        let whole = levels(whole(thing));
        for _ in 0..20 {
            let (x, y) = dice.point(size);
            let window = (x..x + 1 + dice.next(64) as i32, y..y + 1 + dice.next(64) as i32);
            let there: std::collections::BTreeMap<_, _> = whole.iter().filter(|(at, _)| window.0.contains(&at.0) && window.1.contains(&at.1)).map(|(at, level)| (*at, *level)).collect();
            assert_eq!(levels(thing.layers(&window)), there, "seed {seed}, {window:?}");
        }
    }
}
/// A large shape goes with the hand at the frame rate also under a large text that was resized, and so does that text.
/// The bound is far above what a step takes here, and below what it took to find the whole text again for each piece.
#[test]
fn a_drag_under_a_resized_text_costs_no_more_than_the_text_does_once() {
    let mut dice = Dice(9, false, (0, 0));
    let mut drawing = Drawing::default();
    drawing.act_alone(&ops::shape(3, 5, Some(Paint::plain([0; 3])), Some(Paint::plain([200, 30, 30])), &[(60, 40), (1000, 560)]));
    let levels: Vec<u8> = (0..400 * 160).map(|i| if i / 3 % 5 < 2 { 15 } else { dice.next(3) as u8 * 5 }).collect();
    for part in 0..4 { drawing.act_alone(&DrawOp::Letters { gesture: 1, part, paint: Paint::plain([20, 20, 90]).into(), area: Area::new(80, 60 + part as i32 * 40, 400, 40), coverage: libcollab::coverage::pack(&levels[part as usize * 16_000..][..16_000]).into() }); }
    let [shape, text] = [1, 2].map(|local| wire::Id { peer: wire::BEFORE, local });
    drawing.act_alone(&ops::place(text, Area::new(80, 60, 1000, 500), (0, 0)));
    let mut all = Vec::new();
    for id in [shape, text] {
        let thing = drawing.thing(id).unwrap().clone();
        let (at, mut steps) = (thing.place(), Vec::new());
        let mut view = View::new(Area::new(0, 0, 1148, 654), 0);
        view.show(&drawing, Vec::new());
        for step in 0..16 {
            let start = Instant::now();
            view.show(&drawing, vec![(id, thing.changed(&Change::Place { to: at.moved((step, step / 2)), shift: (step, step / 2) }).unwrap())]);
            steps.push(start.elapsed());
        }
        let mut done = drawing.clone();
        done.act_alone(&ops::place(id, at.moved((15, 7)), (15, 7)));
        assert_eq!(first_difference(&view.shown, &done.part(view.area)), None);
        all.push((steps[0], middle(steps)));
    }
    println!("the first step and the others: {:?} with the shape, {:?} with the text", all[0], all[1]);
    assert!(all.iter().all(|(first, step)| *first < Duration::from_millis(400) && *step < Duration::from_millis(80)), "{all:?}");
}
fn saved(drawing: &Drawing) -> Drawing {
    let look = files::Look { at: (-7, 1 << 20), zoom: 90 };
    let opened = files::decode(&files::pack(drawing, look).unwrap()).unwrap_or_else(|why| panic!("{why}"));
    assert_eq!(opened.look, Some(look));
    opened.drawing
}
/// The used rectangle by looking at every pixel: what differs once the paper under all of it is another.
fn used(drawing: &Drawing, area: Area) -> Option<Area> {
    let on = |paint| { let mut drawing = drawing.clone(); drawing.act_alone(&ops::fill((area.x - 4_000, area.y), paint)); drawing.part(area) };
    let (a, b) = (on(Paint::plain([1, 2, 3])), on(Paint::plain([4, 6, 8])));
    let bare = |i: usize| (a.cell(i).0, a.color(i % area.w as usize, i / area.w as usize)) == (0, [1, 2, 3]) && b.color(i % area.w as usize, i / area.w as usize) == [4, 6, 8];
    Area::round((0..(area.w * area.h) as usize).filter(|&i| !bare(i)).map(|i| (area.x + i as i32 % area.w, area.y + i as i32 / area.w)))
}
/// The drawing that a file or a guest gets is the same, whatever happened to its things and wherever they lie, and what is
/// used of it is what the pixels say.
#[test]
fn a_file_and_a_guest_get_the_same_drawing() { comes_back_the_same(); }
#[test]
fn a_drawing_filled_by_rows_comes_back_the_same() { scene::LIMIT.set(0); comes_back_the_same(); }
fn comes_back_the_same() {
    let size = (90, 70);
    for seed in 0..150 {
        let mut dice = Dice(1000 + seed, seed % 4 == 0, (0, 0));
        let mut ground = Canvas::new(size.0, size.1);
        if seed % 3 == 0 { for i in 0..12 { ground.pencil(&[(i, 0), (i * 7, 69)], [i as u8 * 20, 90, 200]); } }
        let mut drawing = Drawing::on_paper(&ground);
        // Some of it lies left of the first pixel and above it, as nearly all does in a few.
        let off = [(0, 0), (-60, -30), (-5_000, 70_000)][seed as usize % 3];
        for step in 0..40 {
            let mut op = some_op(&mut dice, size, &drawing);
            if off != (0, 0) { moved(&mut op, off); }
            drawing.act_alone(&op);
            if step % 8 == 7 {
                let area = drawing.used().unwrap_or(Area::new(0, 0, 9, 9)).wider(40);
                if i64::from(area.w) * i64::from(area.h) < 1 << 17 { assert_eq!(drawing.used(), used(&drawing, area), "seed {seed}, step {step}"); }
            }
        }
        again(&drawing);
        let Some(all) = drawing.used() else { continue };
        if all.w > 16_384 || all.h > 16_384 || i64::from(all.w) * i64::from(all.h) > 16_777_216 { continue; }
        let opened = saved(&drawing);
        assert!(opened.to_bytes() == drawing.to_bytes() && opened.state() == drawing.state() && opened.used() == Some(all), "seed {seed}");
    }
}
/// The same operation elsewhere. A change says where a thing is, which was elsewhere already.
fn moved(op: &mut DrawOp, (dx, dy): Point) {
    let points = |points: &mut std::sync::Arc<[Point]>| *points = points.iter().map(|(x, y)| (x + dx, y + dy)).collect();
    match op {
        DrawOp::Stroke { points: p, .. } | DrawOp::Shape { points: p, .. } => points(p),
        DrawOp::Fill { at, .. } => *at = (at.0 + dx, at.1 + dy),
        DrawOp::Letters { area, .. } => *area = area.moved((dx, dy)),
        _ => {}
    }
}

/// What is used: a line with its thickness, also after it was moved and taken back; nothing where all was erased; and what
/// is as white as the paper. The paper's own color is nothing that is drawn.
#[test]
fn the_used_rectangle_is_what_is_drawn() {
    let red = Paint::plain([200, 0, 0]);
    let mut drawing = Drawing::default();
    assert_eq!(drawing.used(), None);
    drawing.act_alone(&stroke(11, red, &[(-40, -30), (-40, -30)]));
    assert_eq!(drawing.used(), Some(Area::new(-45, -35, 11, 11)));
    drawing.act_alone(&stroke(4, red, &[(10, 0), (20, 0)]));
    let two = drawing.clone();
    assert_eq!(two.used(), Some(Area::new(-45, -35, 68, 38)));
    drawing.act_alone(&ops::erase(40, &[(-40, -30), (-40, -30)]));
    assert_eq!(drawing.used(), Some(Area::new(9, -1, 14, 4)), "what was wiped out does not count");
    drawing.act_alone(&ops::erase(6, &[(8, 0), (8, 0)]));
    assert_eq!(drawing.used().unwrap().x, 12, "half a line counts for what is left of it");
    let id = drawing.shows((18, 0), 1).unwrap();
    let at = drawing.thing(id).unwrap().place();
    drawing.act_alone(&ops::place(id, at.moved((-100, 5)), (-100, 5)));
    assert_eq!(drawing.used().unwrap().x, -88);
    drawing.act_alone(&DrawOp::Change { thing: id, change: Change::Remove });
    assert_eq!(drawing.used(), None);
    drawing.act_alone(&ops::fill((5, 5), Paint { texture: 9, color: [0; 3] }));
    assert!(drawing.used().is_none() && !drawing.is_empty());
    drawing.act_alone(&ops::shape(3, 1, None, Some(Paint::plain([255; 3])), &[(100, 100), (109, 119)]));
    assert_eq!(drawing.used(), Some(Area::new(100, 100, 10, 20)), "white counts");
    // Undo gives an earlier drawing back, which has its own.
    assert_eq!(two.used(), Some(Area::new(-45, -35, 68, 38)));
}
/// A fill finds the edge of a shape that is far larger than a window, colors what lies in it and goes along with it; from
/// outside it colors the paper everywhere, in one step and in no time, however far things lie apart.
#[test]
fn a_fill_finds_an_edge_far_away_or_is_the_paper() {
    let (ink, blue, lava) = (Paint::plain([0; 3]), Paint::plain([30, 60, 220]), Paint { texture: 9, color: [200; 3] });
    let mut drawing = Drawing::default();
    drawing.act_alone(&ops::shape(4, 5, Some(ink), None, &[(-8_000, 9_000), (-8_000, 4_000)]));
    drawing.act_alone(&stroke(3, ink, &[(-8_100, 9_000), (-7_900, 9_010)]));
    let start = Instant::now();
    drawing.act_alone(&ops::fill((-8_000, 8_000), blue));
    let inside = start.elapsed();
    for at in [(-8_000, 13_900), (-12_900, 9_000), (-8_000, 9_100)] { assert_eq!(color(&drawing, at.0, at.1), [30, 60, 220], "{at:?}"); }
    assert_eq!((color(&drawing, -8_000, 14_100), color(&drawing, -8_000, 9_005)), ([255; 3], [0; 3]));
    let id = drawing.around((-8_000, 6_000)).unwrap();
    let at = drawing.thing(id).unwrap().place();
    let mut elsewhere = drawing.clone();
    elsewhere.act_alone(&ops::place(id, at.moved((20_000, 0)), (20_000, 0)));
    assert_eq!((color(&elsewhere, 12_000, 8_000), color(&elsewhere, -8_000, 8_000)), ([30, 60, 220], [255; 3]), "it goes along");
    drawing.act_alone(&stroke(9, ink, &[(3_000_000, -3_000_000), (3_000_001, -3_000_000)]));
    let start = Instant::now();
    drawing.act_alone(&ops::fill((500, 500), lava));
    let outside = start.elapsed();
    println!("a fill of 78 million pixels: {inside:?}; one of the paper: {outside:?}");
    assert!(inside < Duration::from_secs(4) && outside < Duration::from_millis(60));
    assert_eq!(wire::Paint::from(drawing.base()), lava.into());
    for at in [(500, 500), (-8_000_000, 8_000_000), (3_000_100, -3_000_000)] { assert_eq!(drawing.part(Area::new(at.0, at.1, 1, 1)).cell(0).0, 1, "{at:?}"); }
    assert_eq!(color(&drawing, -8_000, 8_000), [30, 60, 220]);
    // A line that is erased shows the paper as it is now, and a white one is still there.
    drawing.act_alone(&ops::erase(30, &[(3_000_000, -3_000_000), (3_000_009, -3_000_000)]));
    assert_eq!(drawing.used().unwrap().x, -13_002);
    again(&drawing);
}
/// Two dots at the farthest corners, and a drawing spread over 100,000 pixels, take what is drawn on them: in memory, in a
/// file, and to paint a window anywhere.
#[test]
fn a_drawing_takes_what_is_drawn_and_not_its_distances() {
    let far = wire::FAR / 2;
    let red = Paint::plain([200, 0, 0]);
    let mut dots = Drawing::default();
    for at in [(-far, -far), (far, far)] { dots.act_alone(&stroke(9, red, &[at])); }
    assert!(dots.to_bytes().len() < 100);
    let look = files::Look { at: (0, 0), zoom: 256 };
    let file = files::pack(&dots, look).unwrap();
    println!("two dots {} pixels apart: {} bytes in a file", 2 * far, file.len());
    assert!(file.len() < 8 << 10);
    assert_eq!(files::decode(&file).unwrap_or_else(|why| panic!("{why}")).drawing.to_bytes(), dots.to_bytes());

    let mut dice = Dice(3, true, (0, 0));
    let mut drawing = Drawing::default();
    for _ in 0..5000 {
        let mut op = scribble(&mut dice, (400, 400));
        moved(&mut op, (dice.next(100_000) as i32 - 50_000, dice.next(100_000) as i32 - 50_000));
        drawing.act_alone(&op);
    }
    assert!(drawing.to_bytes().len() < 3 << 20);
    let mut view = View::new(Area::new(-2_000, 900, 1148, 654), 0);
    let start = Instant::now();
    view.show(&drawing, Vec::new());
    println!("a window on 5,000 strokes over 100,000 pixels: {:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_millis(400));
}
/// A picture from elsewhere is a thing: it moves and changes its size, can be drawn on, erased, and filled, and comes back
/// from a file as it was.
#[test]
fn a_picture_is_a_thing() {
    let mut picture = Canvas::new(130, 70);
    for x in 0..130 { picture.pencil(&[(x, 0), (x, 69)], [x as u8, 90, 200]); }
    assert_eq!(picture.color(60, 30), [60, 90, 200]);
    picture.brush(&[(20, 20), (20, 20)], 15, [255; 3]);
    let mut drawing = Drawing::of_picture(picture.clone().into()).unwrap();
    assert_eq!((drawing.used(), first_difference(&drawing.part(Area::new(0, 0, 130, 70)), &picture)), (Some(Area::new(0, 0, 130, 70)), None));
    let id = drawing.around((60, 30)).unwrap();
    let green = Paint::plain([0, 180, 0]);
    drawing.act_alone(&ops::fill((20, 20), green));
    drawing.act_alone(&ops::erase(9, &[(100, 0), (100, 69)]));
    drawing.act_alone(&stroke(3, green, &[(-9, 60), (90, 60)]));
    drawing.act_alone(&ops::place(id, Area::new(-50, 10, 130, 70), (-50, 10)));
    assert_eq!((color(&drawing, -30, 30), color(&drawing, 50, 40), color(&drawing, 10, 40)), ([0, 180, 0], [255; 3], [60, 90, 200]));
    assert_eq!(saved(&drawing).to_bytes(), drawing.to_bytes());
    drawing.act_alone(&ops::place(id, Area::new(-50, 10, 260, 140), (-50, 10)));
    assert_eq!((color(&drawing, -50 + 41, 51), color(&drawing, -50 + 121, 50)), ([0, 180, 0], [60, 90, 200]));
    again(&drawing);
    assert_eq!(saved(&drawing).to_bytes(), drawing.to_bytes());
}
/// What was erased from a line stays where it was cut, but a line never goes for that alone: one whose ends are dragged so
/// that all of it would lie in the gap is whole again. And one whose box is still there while none of it shows is none.
#[test]
fn a_line_never_lies_in_its_own_gap() {
    let red = Paint::plain([200, 0, 0]);
    let mut drawing = Drawing::default();
    drawing.act_alone(&ops::shape(2, 5, Some(red), None, &[(0, 0), (200, 0)]));
    drawing.act_alone(&ops::erase(40, &[(30, 0), (200, 0)]));
    let id = drawing.shows((5, 0), 0).unwrap();
    for x in [180, 120, 60, 3] {
        let mut now = drawing.clone();
        now.act_alone(&DrawOp::Change { thing: id, change: Change::Points([(x, 0), (200, 0)].into()) });
        assert!(now.used().is_some() && (0..=200).any(|at| now.shows((at, 0), 0) == Some(id)), "from {x}");
    }
}
/// A shape of any size that a hand can give it comes back from a file and to a guest, also with a fill and something erased.
#[test]
fn a_shape_of_12000_pixels_comes_back() {
    let (red, blue) = (Paint::plain([200, 0, 0]), Paint::plain([0, 0, 200]));
    let mut drawing = Drawing::default();
    drawing.act_alone(&ops::shape(3, 5, Some(red), Some(blue), &[(0, 0), (99, 99)]));
    drawing.act_alone(&ops::erase(9, &[(50, 50), (60, 50)]));
    let id = drawing.shows((20, 20), 0).unwrap();
    let start = Instant::now();
    drawing.act_alone(&ops::place(id, Area::new(-6_000, -6_000, 40_000, 12_000), (0, 0)));
    assert_eq!((color(&drawing, 14_200, 60), color(&drawing, 14_200, 1_500)), ([255; 3], [0, 0, 200]));
    assert_eq!(drawing.used(), Some(Area::new(-6_002, -6_002, 40_004, 12_004)));
    again(&drawing);
    println!("a shape of 480 million pixels, resized, measured, and sent: {:?}", start.elapsed());
}
/// Whatever was removed in a long session leaves nothing: neither what was finished nor the last thing of anybody.
#[test]
fn what_was_removed_is_not_remembered() {
    let red = Paint::plain([200, 0, 0]);
    let mut drawing = Drawing::default();
    let id = |peer, local| wire::Id { peer, local };
    for n in 1..2000 {
        drawing.act(id(1, n), &stroke(3, red, &[(n as i32, 5)]));
        drawing.act(id(2, n), &DrawOp::Change { thing: id(1, n), change: Change::Remove });
    }
    assert!(drawing.is_empty());
}
/// A fill takes one whole paint, wherever it is poured, stops at another also when that has the same color, and does not
/// slip through a corner.
#[test]
fn a_fill_takes_one_whole_paint_and_stops_at_another() {
    let (ink, lava, green) = (Paint::plain([1, 2, 3]), Paint { texture: 9, color: [0; 3] }, Paint::plain([1, 200, 3]));
    let of = |paint: Paint, a: Point, b: Point| ops::shape(3, 1, None, Some(paint), &[a, b]);
    let mut two = Drawing::default();
    for op in [of(Paint { texture: 10, ..ink }, (0, 0), (29, 39)), of(ink, (30, 0), (59, 39)), ops::fill((10, 10), lava)] { two.act_alone(&op); }
    assert!(seen(&two, (60, 40)).materials().unwrap().chunks(60).all(|row| row[..30].iter().all(|&m| m == 1) && row[30..].iter().all(|&m| m == 0)));
    for texture in 0..canvas::textures::TEXTURES.len() as u8 {
        for (at, color) in [((3, 3), [210, 60, 40]), ((47, 21), [255; 3]), ((31, 38), [0; 3])] {
            let mut drawing = Drawing::default();
            for op in [of(Paint { texture, color }, (0, 0), (59, 39)), ops::fill(at, green)] { drawing.act_alone(&op); }
            assert!(seen(&drawing, (60, 40)).pixels().chunks(3).all(|p| p == [1, 200, 3]), "{texture} from {at:?}");
        }
    }
    // A line of single steps to the side is no gap for the paper to run through.
    let mut frame = Drawing::default();
    for op in [ops::shape(9, 1, Some(ink), None, &[(0, 20), (20, 0), (40, 20), (20, 40)]), ops::fill((20, 20), green)] { frame.act_alone(&op); }
    assert_eq!((color(&frame, 20, 5), color(&frame, 1, 1), frame.base() == scene::Drawing::default().base()), ([1, 200, 3], [255; 3], true));
}
/// What a user erased stays erased, however small the thing gets on the way and however large afterwards. A size at which
/// nothing of it would show is one that it does not get.
#[test]
fn what_was_erased_stays_erased_through_every_size() {
    let red = Paint::plain([200, 0, 0]);
    let mut drawing = Drawing::default();
    drawing.act_alone(&ops::shape(3, 1, None, Some(red), &[(0, 0), (99, 99)]));
    let id = drawing.around((50, 50)).unwrap();
    drawing.act_alone(&ops::erase(99, &[(46, -20), (46, 120)]));
    assert_eq!((color(&drawing, 20, 50), color(&drawing, 98, 50), drawing.used()), ([255; 3], [200, 0, 0], Some(Area::new(96, 0, 4, 100))));
    for side in [1, 2, 3, 5, 10, 50] {
        let mut now = drawing.clone();
        for to in [Area::new(0, 0, side, side), Area::new(0, 0, 100, 100)] {
            now.act_alone(&ops::place(id, to, (0, 0)));
            assert!(now.used().is_some(), "{side}: something of it shows");
        }
        assert!(now.used() == drawing.used() && now.part(Area::new(0, 0, 100, 100)).same(&drawing.part(Area::new(0, 0, 100, 100))), "{side}");
        again(&now);
    }
}
/// A fill stops at a line that divides a shape, also in one so large that it goes by rows.
#[test]
fn a_fill_of_a_large_shape_stops_at_a_divider() {
    let (ink, red, blue) = (Paint::plain([0; 3]), Paint::plain([200, 0, 0]), Paint::plain([0, 0, 200]));
    let mut drawing = Drawing::default();
    drawing.act_alone(&ops::shape(3, 5, Some(ink), None, &[(0, 0), (3_999, 2_999)]));
    let id = drawing.shows((0, 1_000), 0).unwrap();
    drawing.act_alone(&ops::shape(2, 5, Some(ink), None, &[(300, 0), (300, 2_999)]));
    drawing.act_alone(&ops::fill((2_000, 1_500), red));
    let at = |drawing: &Drawing| [(150, 1_500), (296, 5), (304, 5), (3_990, 2_990), (300, 1_500), (-50, 50)].map(|(x, y)| color(drawing, x, y));
    assert_eq!(at(&drawing), [[255; 3], [255; 3], [200, 0, 0], [200, 0, 0], [0; 3], [255; 3]]);
    drawing.act_alone(&ops::fill((150, 1_500), blue));
    assert_eq!(at(&drawing), [[0, 0, 200], [0, 0, 200], [200, 0, 0], [200, 0, 0], [0; 3], [255; 3]]);
    again(&drawing);
    // Both go along with the shape that they are in.
    drawing.act_alone(&ops::place(id, drawing.thing(id).unwrap().place().moved((10_000, 0)), (10_000, 0)));
    assert_eq!([(10_150, 1_500), (13_990, 2_990), (2_000, 1_500)].map(|(x, y)| color(&drawing, x, y)), [[0, 0, 200], [200, 0, 0], [255; 3]]);
}
/// To measure a text that was pulled very large, or a line of spray paint across a large drawing, takes its strips and never
/// a picture of all of it. The numbers are what is there.
#[test]
fn a_large_thing_is_measured_by_its_strips() {
    let red = Paint::plain([200, 0, 0]);
    let levels: Vec<u8> = (0..24 * 12).map(|i| if i % 24 == 0 || i % 24 == 20 { 15 } else { 0 }).collect();
    let mut drawing = Drawing::default();
    drawing.act_alone(&DrawOp::Letters { gesture: 1, part: 0, paint: red.into(), area: Area::new(0, 0, 24, 12), coverage: libcollab::coverage::pack(&levels).into() });
    let id = drawing.shows((0, 5), 0).unwrap();
    let start = Instant::now();
    drawing.act_alone(&ops::place(id, Area::new(0, 0, 60_000, 30_000), (0, 0)));
    let text = drawing.used().unwrap();
    let after = start.elapsed();
    assert!(text.x == 0 && text.y == 0 && text.h == 30_000 && (51_000..54_000).contains(&text.w), "{text:?}");
    let mut drawing = Drawing::default();
    let start = Instant::now();
    drawing.act_alone(&stroke(40, Paint { texture: 3, ..red }, &[(0, 0), (30_000, 30_000)]));
    let spray = drawing.used().unwrap();
    println!("a text of 1,800 million pixels: {after:?}; spray paint across 900 million: {:?}", start.elapsed());
    assert!(spray.x <= 0 && spray.x >= -41 && (30_000..30_082).contains(&spray.w) && (30_000..30_082).contains(&spray.h), "{spray:?}");
    assert!(after < Duration::from_secs(12) && start.elapsed() < Duration::from_secs(12));
}
/// What is poured between four lines takes memory for its edge and not for its area, here, in a file, and with everybody.
#[test]
fn a_large_pour_between_lines_takes_its_edge() {
    let (ink, red, blue) = (Paint::plain([0; 3]), Paint::plain([200, 0, 0]), Paint::plain([0, 0, 200]));
    const FAR: i32 = 25_000;
    let mut drawing = Drawing::default();
    for ends in [[(0, 0), (FAR, 0)], [(FAR, 0), (FAR, FAR)], [(FAR, FAR), (0, FAR)], [(0, FAR), (0, 0)]] { drawing.act_alone(&ops::shape(2, 5, Some(ink), None, &ends)); }
    for (paint, shows) in [(red, [200, 0, 0]), (blue, [0, 0, 200])] {
        let empty = drawing.clone();
        let start = Instant::now();
        drawing.act_alone(&ops::fill((900, 900), paint));
        println!("a pour of 625 million pixels: {:?}, {} KiB in a file, {} MiB here", start.elapsed(), drawing.to_bytes().len() >> 10, canvas::Kept::beside(&drawing, &empty) >> 20);
        assert_eq!([(3, 3), (12_345, 23_456), (FAR - 3, FAR - 3), (0, 50), (-3, 50)].map(|(x, y)| color(&drawing, x, y)), [shows, shows, shows, [0; 3], [255; 3]]);
        assert!(drawing.to_bytes().len() < 4 << 20 && canvas::Kept::beside(&drawing, &empty) < 64 << 20);
    }
    drawing = again(&drawing);
    drawing.act_alone(&ops::erase(40, &[(9_000, 9_000)]));
    assert_eq!((color(&drawing, 9_000, 9_000), color(&drawing, 9_050, 9_000)), ([255; 3], [0, 0, 200]));
    again(&drawing);
}
/// A fill in a picture takes what is of its color there up to the picture's edge, wherever that lies, and no paper round it.
#[test]
fn a_fill_in_a_picture_ends_with_the_picture() {
    let (red, green) = ([200, 0, 0], Paint::plain([0, 180, 0]));
    // The last one is of more pixels than a fill goes through one by one.
    for (w, h, color_of) in [(300, 200, red), (128, 128, red), (300, 200, [255; 3]), (4_096, 3_000, red)] {
        let mut drawing = Drawing::of_picture(Canvas::from_pixels(w, h, &color_of.repeat(w * h)).unwrap().into()).unwrap();
        let base = drawing.base();
        let (w, h) = (w as i32, h as i32);
        drawing.act_alone(&ops::fill((w / 2, h / 2), green));
        for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1), (w / 2, h / 2)] { assert_eq!(color(&drawing, x, y), [0, 180, 0], "{w} by {h} at {x}, {y}"); }
        for (x, y) in [(-1, 5), (5, -1), (w, 5), (5, h)] { assert_eq!(color(&drawing, x, y), [255; 3], "{w} by {h} at {x}, {y}"); }
        assert!(drawing.base() == base && drawing.used() == Some(Area::new(0, 0, w, h)));
        again(&drawing);
    }
}
/// To draw on a photo costs what is drawn: its pixels are read for the drawing's state once.
#[test]
fn a_stroke_on_a_photo_does_not_read_the_photo() {
    let pixels: Vec<u8> = (0..1_400 * 1_000 * 3u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    let mut drawing = Drawing::of_picture(Canvas::from_pixels(1_400, 1_000, &pixels).unwrap().into()).unwrap();
    let time = |drawing: &Drawing| { let start = Instant::now(); let state = drawing.state(); (start.elapsed(), state) };
    let (first, mut last) = time(&drawing);
    let mut others = Vec::new();
    for i in 0..9 {
        let line = [(100 + i * 90, 100), (150 + i * 90, 800)];
        drawing.act_alone(&if i % 3 == 0 { ops::erase(9, &line) } else { stroke(5, Paint::plain([i as u8; 3]), &line) });
        let (took, state) = time(&drawing);
        assert!(state != last);
        (last, _) = (state, others.push(took));
    }
    let after = middle(others);
    println!("the state of a drawing with a photo: {first:?}, and after each stroke {after:?}");
    assert!(after * 10 < first, "{first:?}, {after:?}");
}
/// Undo keeps as many pictures as its memory is for, and always the last step, however large what that took away is.
#[test]
fn undo_counts_the_pictures_that_it_keeps() {
    let photo = |i: u8| Drawing::of_picture(Canvas::from_pixels(2_048, 2_048, &[i, 90, 200].repeat(2_048 * 2_048)).unwrap().into()).unwrap();
    let mut history = canvas::History::new(Drawing::default());
    for i in 0..8 { history.push(photo(i)); }
    // Each takes 12 MiB or more.
    assert!((1..=4).contains(&history.undo_depth()), "{}", history.undo_depth());
    // One that all states share counts once at most.
    let mut history = canvas::History::new(photo(1));
    for i in 0..20 { let mut next = history.canvas().clone(); next.act_alone(&stroke(3, Paint::plain([9; 3]), &[(i * 9, 5)])); history.push(next); }
    assert_eq!(history.undo_depth(), 20);
    let mut history = canvas::History::new(Drawing::of_picture(Canvas::from_pixels(4_096, 4_096, &vec![7; 4_096 * 4_096 * 3]).unwrap().into()).unwrap());
    history.push(Drawing::default());
    assert!(history.undo() && color(history.canvas(), 4_000, 4_000) == [7; 3]);
}
