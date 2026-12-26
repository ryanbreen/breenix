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
use scene::Drawing;
use std::time::{Duration, Instant};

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
fn middle(mut times: Vec<Duration>) -> Duration { times.sort(); times[times.len() / 2] }

/// After 5,000 strokes, one more takes as long as on an empty drawing, and so does finding a thing; taking one of the
/// first in hand and pulling it goes at the frame rate; and all of it takes a few MiB. The bounds are far above what
/// each takes here, and far below what it would take if it went through all of them.
#[test]
fn a_drawing_of_5000_strokes_costs_what_an_empty_one_does() {
    let size = (1148, 654);
    let mut dice = Dice(41, true);
    let mut drawing = Drawing::new(size.0, size.1);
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
    let bytes = drawing.to_bytes(None);
    println!("a stroke: {first:?} among the first 500, {last:?} among the last, {:?} on pixels alone; {} KiB in a file", middle(alone), bytes.len() >> 10);
    assert!(last < first * 3 + Duration::from_micros(200), "{first:?}, then {last:?}");
    assert!(bytes.len() < 3 << 20);
    assert!(first_difference(&drawing, &drawing.render()).is_none());

    let looks: Vec<Duration> = (0..500).map(|_| { let at = dice.point(size); let start = Instant::now(); std::hint::black_box(pick(&drawing, at, 6)); start.elapsed() }).collect();
    let mut worst = Duration::ZERO;
    let mut steps = Vec::new();
    for local in [1, 40, 900, 2500, 4990] {
        let id = wire::Id { peer: wire::BEFORE, local };
        let thing = drawing.thing(id).unwrap();
        let (at, mut lift) = (thing.place(), None);
        for step in 0..60 {
            let change = if step < 30 { Change::Place { to: at.moved((step * 3, step)), shift: (step * 3, step) } } else { Change::Place { to: Area { w: at.w + step * 4, h: at.h + step * 2, ..at }, shift: (0, 0) } };
            let start = Instant::now();
            lift = drawing.lift(lift, vec![(id, thing.changed(&change).unwrap())]).0;
            let took = start.elapsed();
            if step == 0 { worst = worst.max(took); } else { steps.push(took); }
        }
    }
    let (look, slowest) = (middle(looks), *steps.iter().max().unwrap());
    let step = middle(steps);
    println!("to find a thing: {look:?}; to take one in hand: up to {worst:?}; a step of a drag: {step:?}, at most {slowest:?}");
    assert!(look < Duration::from_millis(1) && worst < Duration::from_millis(60) && step < Duration::from_millis(8));
    let start = Instant::now();
    let opened = Drawing::from_bytes(size.0, size.1, &bytes, None).unwrap();
    println!("to open it: {:?}", start.elapsed());
    assert!(opened.same(&drawing));
}

/// At the most things that a drawing remembers, the lowest one becomes part of the ground: the picture stays the same,
/// pixel for pixel, and only that one is not taken any more. However much is drawn, the drawing gets no larger.
#[test]
fn past_the_limit_the_lowest_strokes_become_ground_and_no_pixel_changes() {
    let size = (300, 200);
    let mut dice = Dice(77, true);
    let mut drawing = Drawing::new(size.0, size.1);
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
    assert!(first_difference(&drawing, &plain).is_none());
    let kept = |drawing: &Drawing| (1..=30_000).filter(|&local| drawing.thing(wire::Id { peer: wire::BEFORE, local }).is_some()).count();
    let now = kept(&drawing);
    assert!((19_000..=20_000).contains(&now), "{now}");
    let bytes = drawing.to_bytes(None).len();
    for _ in 0..3000 { let op = dot(&mut dice); drawing.act_alone(&op); flat(&mut plain, &op); }
    assert!(first_difference(&drawing, &plain).is_none() && kept(&drawing) <= 20_000);
    assert!(drawing.to_bytes(None).len() < bytes + (128 << 10));
    // Long strokes reach the limit on memory first.
    let long: Vec<_> = (0..2000).map(|i| (i % 300, i / 10)).collect();
    for _ in 0..3000 { let op = stroke(1, dice.paint(), &long); drawing.act_alone(&op); flat(&mut plain, &op); }
    assert!(first_difference(&drawing, &plain).is_none());
    assert!(kept(&drawing) < 4000 && drawing.to_bytes(None).len() < 24 << 20);
}

fn differences(a: &Canvas, b: &Canvas) -> Vec<(usize, usize)> {
    let (w, h) = a.dimensions();
    (0..w * h).map(|i| (i % w, i / w)).filter(|&(x, y)| a.color(x, y) != b.color(x, y) || a.cell(y * w + x) != b.cell(y * w + x)).collect()
}
fn first_difference(a: &Canvas, b: &Canvas) -> Option<(usize, usize)> { differences(a, b).first().copied() }

/// What is in hand shows as it will be on the drawing once it is let go, in its place in the order, whatever was drawn
/// meanwhile, and only the parts that are named differ from the picture before.
#[test]
fn a_thing_in_hand_shows_as_it_will_be() {
    let size = (120, 90);
    for seed in 0..120 {
        let mut dice = Dice(seed * 13 + 5, seed % 2 == 0);
        let mut drawing = Drawing::new(size.0, size.1);
        for _ in 0..14 { let op = some_op(&mut dice, size, &drawing); drawing.act_alone(&op); }
        let (mut lift, mut before): (Option<scene::lift::Lift>, Canvas) = (None, drawing.canvas().clone());
        let Some(id) = pick(&drawing, (60, 45), 30).or_else(|| pick(&drawing, (30, 20), 30)) else { continue };
        for step in 0..12 {
            // Somebody else draws while it is in hand.
            if step % 5 == 4 { let op = some_op(&mut dice, size, &drawing); drawing.act_alone(&op); before = drawing.canvas().clone(); lift = None; }
            let Some(thing) = drawing.thing(id).cloned() else { break };
            let by = (dice.next(40) as i32 - 20, dice.next(40) as i32 - 20);
            let (at, shift) = (thing.place(), thing.shift());
            let change = if step % 2 == 0 { Change::Place { to: at.moved(by), shift: (shift.0 + by.0, shift.1 + by.1) } } else { Change::Place { to: Area { w: (at.w + by.0).max(1), h: (at.h + by.1).max(1), ..at }, shift } };
            let (now, areas) = drawing.lift(lift.take(), vec![(id, thing.changed(&change).unwrap())]);
            let now = now.unwrap();
            let mut done = drawing.clone();
            done.act_alone(&DrawOp::Change { thing: id, change });
            assert_eq!(first_difference(now.picture(), done.canvas()), None, "seed {seed}, step {step}");
            for (x, y) in differences(now.picture(), &before) { assert!(areas.iter().any(|a| a.has((x as i32, y as i32))), "seed {seed}, step {step}: {x}, {y} changed beside {areas:?}"); }
            before = now.picture().clone();
            lift = Some(now);
        }
        let (none, areas) = drawing.lift(lift, Vec::new());
        assert!(none.is_none());
        for (x, y) in differences(drawing.canvas(), &before) { assert!(areas.iter().any(|a| a.has((x as i32, y as i32))), "seed {seed}: {x}, {y} stays"); }
    }
}

/// Without a change of a thing, a drawing has the pixels that the canvas alone would have. Colors differ, because a
/// press on crayon in an area of its color takes the crayon, which the pixels alone do not say, and letters have hard
/// edges, because soft ones follow the ground when that is filled.
fn flat(canvas: &mut Canvas, op: &DrawOp) {
    let within = (0..canvas.dimensions().0 as i32, 0..canvas.dimensions().1 as i32);
    let paint = |p: &Option<wire::Paint>| p.map(Paint::from);
    match op {
        DrawOp::Stroke { look, points, .. } => canvas.stroke(points, look.width.into(), paint(&look.line).unwrap()),
        DrawOp::Shape { tool, look, points, .. } => {
            let both = look.line.is_some() && look.inside.is_some();
            for (style, ink) in [(if both { Style::Both } else { Style::Filled }, &look.inside), (Style::Outline, &look.line)] {
                let Some(paint) = paint(ink).filter(|_| *tool != 2 || style == Style::Outline) else { continue };
                // The line of a shape with both comes after, in its own paint.
                let (paint, rows) = Shape::new(usize::from(*tool), style, look.width.into(), points).layers(paint, &within).remove(0);
                canvas.paint_rows((0, 0), &rows, paint, (0, 0));
            }
        }
        DrawOp::Fill { at, paint, .. } => canvas.fill_with(*at, (*paint).into()),
        DrawOp::Letters { paint, area, coverage, .. } => canvas.letters((area.x, area.y), area.w as usize, libcollab::coverage::runs(coverage), (*paint).into()),
        _ => unreachable!(),
    }
}
#[test]
fn drawing_looks_as_it_did_on_the_canvas_alone() {
    let size = (90, 70);
    for seed in 0..200 {
        let mut dice = Dice(seed, true);
        let mut specks = false;
        let (mut drawing, mut canvas) = (Drawing::new(size.0, size.1), Canvas::new(size.0, size.1));
        for step in 0..25 {
            let op = some_op(&mut dice, size, &drawing);
            if matches!(op, DrawOp::Change { .. }) { continue; }
            // A fill on crayon fills the bare specks at its edge too, and leaves what was erased. On a texture it goes by
            // the thing's paint, which the pixels alone can hide.
            let other = |at: Point| canvas.seen((at.0 as usize, at.1 as usize)).0.leaves_specks() || drawing.shows(at, 0).and_then(|id| drawing.thing(id)).and_then(|thing| thing.layers(&(at.0..at.0 + 1, at.1..at.1 + 1)).pop())
                .is_some_and(|layer| match layer { scene::Layer::Rows { paint, .. } | scene::Layer::Levels { paint, .. } => paint.solid().is_none() && paint != canvas.seen((at.0 as usize, at.1 as usize)).0 });
            if matches!(op, DrawOp::Fill { at, .. } if specks || other(at)) { continue; }
            // What fills a shape shows through the specks of a crayon line round it, where the pixels alone leave it bare.
            specks |= matches!(&op, DrawOp::Stroke { look, .. } | DrawOp::Shape { look, .. } if look.line.is_some_and(|paint| Paint::from(paint).leaves_specks()));
            flat(&mut canvas, &op);
            drawing.act_alone(&op);
            let other = differences(&drawing, &canvas);
            assert!(other.is_empty(), "seed {seed}, step {step}, {op:?}: {other:?}");
        }
    }
}
/// The canvas is what its things give, whatever happened to them, and so is the drawing that a file or a guest gets.
#[test]
fn the_canvas_is_what_its_things_and_the_paper_give() {
    let size = (90, 70);
    for seed in 0..150 {
        let mut dice = Dice(1000 + seed, seed % 4 == 0);
        let mut ground = Canvas::new(size.0, size.1);
        if seed % 3 == 0 { for i in 0..12 { ground.pencil(&[(i, 0), (i * 7, 69)], [i as u8 * 20, 90, 200]); } }
        let mut drawing = Drawing::from(ground);
        for step in 0..40 {
            let op = some_op(&mut dice, size, &drawing);
            drawing.act_alone(&op);
            assert_eq!(first_difference(&drawing, &drawing.render()), None, "seed {seed}, step {step}, {op:?}");
        }
        let bytes = drawing.to_bytes(None);
        let same = Drawing::from_bytes(size.0, size.1, &bytes, None).expect("its own bytes");
        assert!(same.same(&drawing), "seed {seed}: {:?}", first_difference(&same, &drawing));
        assert_eq!(same.to_bytes(None), bytes);
        let png = files::encode("cat.png", &drawing, size.0, size.1).unwrap();
        let (opened, message) = files::decode("cat.png", &png, 0, 0).unwrap();
        assert!(message.is_none() && opened.same(&drawing) && opened.to_bytes(None) == bytes, "seed {seed}");
    }
}
