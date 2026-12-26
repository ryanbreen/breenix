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
/// The drawing that somebody gets who opens or joins: all of it, or the test stops.
fn again(drawing: &Drawing) -> Drawing {
    let ((w, h), bytes) = (drawing.dimensions(), drawing.to_bytes(None));
    let same = Drawing::from_bytes(w, h, &bytes, None).expect("its own bytes");
    assert_eq!(first_difference(&same, drawing), None);
    assert!(same.to_bytes(None) == bytes && same.state() == drawing.state());
    same
}
/// Whatever width a template gives a line, and however large a circle is on the largest pictures, it comes back.
#[test]
fn the_widest_line_and_the_largest_circle_come_back() {
    let (red, blue) = (Paint::plain([200, 0, 0]), Paint::plain([0, 0, 200]));
    for (size, width) in [((1000, 600), 110), ((60, 40), 255), ((4096, 1024), 100), ((1024, 4096), 255)] {
        let end = (size.0 as i32 - 1, size.1 as i32 - 1);
        let mut drawing = Drawing::new(size.0, size.1);
        let mut wide = ops::look(width, Some(red), Some(blue));
        wide.edge = Some((width, blue.into()));
        for op in [stroke(width, red, &[(3, 5), end]), DrawOp::Shape { gesture: 1, tool: 9, look: wide, points: [(0, 0), end, (0, end.1)].into() }, ops::shape(4, width, Some(red), Some(blue), &[(0, 0), end])] { drawing.act_alone(&op); }
        let png = files::encode("cat.png", &drawing, size.0, size.1).unwrap();
        let opened = files::decode("cat.png", &png, 0, 0).unwrap().0;
        assert!(opened.to_bytes(None) == drawing.to_bytes(None), "{size:?}");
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
        let mut drawing = Drawing::new(200, 200);
        drawing.act_alone(&ops::shape(2, 21, Some(red), None, &[turn((40, 100)), turn((99, 100))]));
        drawing.act_alone(&ops::erase(7, &[turn((60, 92)), turn((80, 92))]));
        drawing.act_alone(&ops::erase(3, &[turn((70, 108)), turn((70, 108))]));
        let id = drawing.shows(turn((45, 100)), 0).unwrap();
        // Which pixels across the line are bare, at a place along it.
        let bare = |drawing: &Drawing, x: i32| (85..116).map(|y| { let (x, y) = turn((x, y)); drawing.color(x as usize, y as usize) == [255; 3] }).collect::<Vec<_>>();
        let before = bare(&drawing, 70);
        assert_eq!(before.iter().filter(|b| **b).count(), 10 + 7 - 1 + 3);
        for long in [119, 40] {
            let (at, to) = (turn((40, 100)), turn((long, 1)));
            drawing.act_alone(&ops::place(id, Area::new(at.0, at.1, to.0, to.1), (0, 0)));
            assert_eq!(bare(&drawing, 40 + (30 * (long - 1) + 29) / 59), before, "{long} pixels long, upright: {upright}");
        }
    }
    // One that is pressed flat keeps it too.
    let mut drawing = Drawing::new(200, 100);
    drawing.act_alone(&ops::shape(2, 9, Some(red), None, &[(20, 20), (99, 79)]));
    drawing.act_alone(&ops::erase(41, &[(80, 20), (80, 79)]));
    let id = drawing.shows((30, 28), 2).unwrap();
    drawing.act_alone(&ops::place(id, Area::new(20, 50, 80, 1), (0, 0)));
    for y in 44..57 { assert_eq!(drawing.color(80, y), [255; 3], "{y}"); }
    assert_eq!(drawing.color(30, 50), [200, 0, 0]);
}
/// A fill in a loop of the widest pen goes to the middle of its line, once for each pixel of it. It took memory for
/// each way there is to a pixel, which is all that there is where the sides are slanted.
#[test]
fn a_fill_in_a_loop_of_the_widest_pen_takes_no_more_than_its_pixels() {
    let (size, slime) = ((700, 700), Paint { texture: 10, color: [40, 200, 60] });
    let mut drawing = Drawing::new(size.0, size.1);
    drawing.act_alone(&stroke(100, Paint::plain([20, 20, 200]), &[(350, 60), (640, 350), (350, 640), (60, 350), (350, 60)]));
    drawing.act_alone(&ops::fill((350, 350), slime));
    let id = drawing.shows((350, 350), 0).unwrap();
    let layers = drawing.thing(id).unwrap().all();
    let [scene::Layer::Rows { rows, .. }, scene::Layer::Rows { .. }] = &layers[..] else { panic!("{} layers", layers.len()) };
    // The line's inner side has its corners at 131 and 570 there, and the paint goes 50 steps under it.
    let row = &rows.iter().find(|row| row.0 == 350).unwrap().1;
    assert!((80..=82).contains(&row.start) && (620..=622).contains(&row.end), "{row:?}");
    drawing.act_alone(&ops::place(id, drawing.thing(id).unwrap().place().moved((5, 5)), (5, 5)));
    assert_eq!(first_difference(&drawing, &drawing.render()), None);
    again(&drawing);
}
/// A dot is as large as its pen, also when that is chosen later, for whoever opens the drawing or joins it.
#[test]
fn a_dot_with_another_width_is_the_same_for_who_opens_it() {
    let red = Paint::plain([200, 0, 0]);
    let wider = |drawing: &Drawing, id, width| DrawOp::Change { thing: id, change: Change::Look(wire::Look { width, ..drawing.thing(id).unwrap().look() }) };
    let mut drawing = Drawing::new(100, 80);
    drawing.act_alone(&stroke(5, red, &[(40, 40)]));
    let id = drawing.shows((40, 40), 0).unwrap();
    drawing.act_alone(&wider(&drawing, id, 21));
    let mut drawn = Drawing::new(100, 80);
    drawn.act_alone(&stroke(21, red, &[(40, 40)]));
    assert!(drawing.same(&drawn));
    again(&drawing);
    // Moved, with a part erased that stays where it is, and then in another size, which the pen's no longer changes.
    let place = |drawing: &Drawing| drawing.thing(id).unwrap().place();
    drawing.act_alone(&ops::place(id, place(&drawing).moved((10, 5)), (10, 5)));
    drawing.act_alone(&ops::erase(3, &[(45, 45)]));
    drawing.act_alone(&wider(&drawing, id, 12));
    assert!(drawing.color(45, 45) == [255; 3] && drawing.color(50, 45) == [200, 0, 0] && place(&drawing).w == 12);
    again(&drawing);
    drawing.act_alone(&ops::place(id, Area { w: 30, h: 20, ..place(&drawing) }, (10, 5)));
    let before = drawing.canvas().clone();
    drawing.act_alone(&wider(&drawing, id, 40));
    assert!(drawing.same(&before) && place(&drawing).w == 30);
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
        let mut drawing = Drawing::new(120, 60);
        drawing.act(id(1, 1), &op(0));
        remove(&mut drawing);
        for part in [1, 2] { drawing.act(id(1, 1 + part), &op(part)); }
        assert!(drawing.is_blank() && !drawing.has_things(), "a part of it is back");
        drawing.act(id(1, 9), &op(0));
        assert_eq!(drawing.shows((15, 20), 0), Some(id(1, 9)), "the next one is another thing");
        let mut drawing = Drawing::new(120, 60);
        drawing.act(id(1, 1), &op(0));
        drawing.act(id(2, 1), &ops::erase(40, &[(0, 20), (32, 20)]));
        assert!(!drawing.has_things());
        for part in [1, 2] { drawing.act(id(1, 1 + part), &op(part)); }
        assert_eq!((drawing.shows((45, 20), 0), drawing.shows((65, 20), 0)), (Some(id(1, 1)), Some(id(1, 1))));
        remove(&mut drawing);
        assert!(drawing.is_blank() && !drawing.has_things());
    }
}
/// What a thing paints in a window is what all of it has there, for a text in every size too.
#[test]
fn a_window_shows_the_part_of_the_whole() {
    let mut dice = Dice(5, false);
    let size = (120, 90);
    for seed in 0..60 {
        let mut drawing = Drawing::new(size.0, size.1);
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
        let whole = levels(thing.all());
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
    let mut dice = Dice(9, false);
    let mut drawing = Drawing::new(1148, 654);
    drawing.act_alone(&ops::shape(3, 5, Some(Paint::plain([0; 3])), Some(Paint::plain([200, 30, 30])), &[(60, 40), (1000, 560)]));
    let levels: Vec<u8> = (0..400 * 160).map(|i| if i / 3 % 5 < 2 { 15 } else { dice.next(3) as u8 * 5 }).collect();
    for part in 0..4 { drawing.act_alone(&DrawOp::Letters { gesture: 1, part, paint: Paint::plain([20, 20, 90]).into(), area: Area::new(80, 60 + part as i32 * 40, 400, 40), coverage: libcollab::coverage::pack(&levels[part as usize * 16_000..][..16_000]).into() }); }
    let [shape, text] = [1, 2].map(|local| wire::Id { peer: wire::BEFORE, local });
    drawing.act_alone(&ops::place(text, Area::new(80, 60, 1000, 500), (0, 0)));
    let mut all = Vec::new();
    for id in [shape, text] {
        let thing = drawing.thing(id).unwrap().clone();
        let (at, mut lift, mut steps) = (thing.place(), None, Vec::new());
        for step in 0..16 {
            let start = Instant::now();
            lift = drawing.lift(lift, vec![(id, thing.changed(&Change::Place { to: at.moved((step, step / 2)), shift: (step, step / 2) }).unwrap())]).0;
            steps.push(start.elapsed());
        }
        let mut done = drawing.clone();
        done.act_alone(&ops::place(id, at.moved((15, 7)), (15, 7)));
        assert_eq!(first_difference(lift.unwrap().picture(), &done), None);
        all.push((steps[0], middle(steps)));
    }
    println!("the first step and the others: {:?} with the shape, {:?} with the text", all[0], all[1]);
    assert!(all.iter().all(|(first, step)| *first < Duration::from_millis(400) && *step < Duration::from_millis(80)), "{all:?}");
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
        assert_eq!(same.state(), drawing.state());
        let png = files::encode("cat.png", &drawing, size.0, size.1).unwrap();
        let (opened, message) = files::decode("cat.png", &png, 0, 0).unwrap();
        assert!(message.is_none() && opened.same(&drawing) && opened.to_bytes(None) == bytes && opened.state() == drawing.state(), "seed {seed}");
    }
}
