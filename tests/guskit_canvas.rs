#[path = "../userspace/programs/src/guskit/canvas.rs"]
mod canvas;

use canvas::{shape::{self, Shape, Style}, textures::{Paint, TEXTURES}, Canvas};
const K: [u8; 3] = [1, 2, 3];
const W: [u8; 3] = [255; 3];
fn check(c: &Canvas, rows: [&str; 8]) {
    let expected: Vec<u8> = rows.iter().flat_map(|r| r.bytes()).flat_map(|p| if p == b'#' { K } else { W }).collect();
    assert_eq!(c.pixels(), expected);
}
#[test]
fn pencil_polyline_and_clipping() {
    let mut c = Canvas::new(8, 8);
    c.pencil(&[(-1, 0), (2, 0), (2, 2)], K);
    check(&c, ["###.....", "..#.....", "..#.....", "........", "........", "........", "........", "........"]);
}
#[test]
fn brush_discs_follow_the_line() {
    let mut c = Canvas::new(8, 8);
    c.brush(&[(1, 1), (2, 1)], 5, K);
    check(&c, ["#####...", "#####...", "#####...", "####....", "........", "........", "........", "........"]);
}
#[test]
fn brush_sizes_and_eraser_background() {
    let mut c = Canvas::new(8, 8);
    c.brush(&[(0, 0)], 21, K);
    c.erase(&[(0, 0)], 11);
    check(&c, ["......##", "......##", "......##", ".....###", "....####", "...#####", "########", "########"]);
}
/// How far a place is from a path, by the plain formula.
fn away(path: &[(i32, i32)], (x, y): (f64, f64)) -> f64 {
    path.windows(2).map(|p| {
        let ((ax, ay), (bx, by)) = ((f64::from(p[0].0), f64::from(p[0].1)), (f64::from(p[1].0), f64::from(p[1].1)));
        let (dx, dy) = (bx - ax, by - ay);
        let along = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy).max(1.0)).clamp(0.0, 1.0);
        (x - ax - along * dx).hypot(y - ay - along * dy)
    }).fold(f64::MAX, f64::min)
}
fn painted(c: &Canvas) -> impl Iterator<Item = (i32, i32)> + '_ {
    let width = c.dimensions().0;
    c.pixels().chunks_exact(3).enumerate().filter(|(_, p)| *p != [255; 3]).map(move |(i, _)| ((i % width) as i32, (i / width) as i32))
}
#[test]
fn a_thick_line_is_as_thick_at_every_angle() {
    for width in [2, 3, 5, 12, 21, 40, 99] {
        for (dx, dy) in [(150, 0), (0, 150), (150, 7), (-140, 40), (131, 77), (-106, -106), (60, 133), (9, -150)] {
            let mut c = Canvas::new(500, 500);
            c.shape(&Shape::new(shape::LINE, Style::Outline, width, &[(250, 250), (250 + dx, 250 + dy)]), Paint::plain(K));
            let long = f64::from(dx).hypot(f64::from(dy));
            // Its area is that of a bar with two round ends. A line at 45 degrees has only whole
            // diagonals of pixels, each 0.71 wide, and as many on both sides of its middle.
            let miss = if dx == dy { 0.71 } else { 0.2 };
            let area = long * f64::from(width) + std::f64::consts::PI * f64::from(width * width) / 4.0;
            let count = painted(&c).count() as f64;
            assert!((count - area).abs() <= long * miss + 8.0, "{width} wide along ({dx}, {dy}): {count} pixels for {area}");
        }
    }
}
#[test]
fn joints_are_closed_and_a_shape_past_the_edge_is_the_same_one_cut_off() {
    // Sharp and flat corners, a side of no length, and corners outside the smaller canvas.
    let star = [(60, 10), (90, 110), (5, 45), (5, 45), (115, 40), (30, 112)];
    let closed: Vec<(i32, i32)> = star.iter().chain(&star[..1]).copied().collect();
    for width in [2, 3, 9, 26] {
        let half = f64::from(width) / 2.0;
        let shift = if width % 2 == 0 { 0.5 } else { 0.0 };
        let mut c = Canvas::new(160, 160);
        c.shape(&Shape::new(shape::POLYGON, Style::Outline, width, &star), Paint::plain(K));
        let on: std::collections::BTreeSet<(i32, i32)> = painted(&c).collect();
        for (x, y) in (0..160).flat_map(|y| (0..160).map(move |x| (x, y))) {
            let far = away(&closed, (f64::from(x) - shift, f64::from(y) - shift));
            if (far - half).abs() > 1e-6 { assert_eq!(on.contains(&(x, y)), far < half, "{width} wide at ({x}, {y}), {far} away"); }
        }
        for style in Style::ALL {
            for tool in [shape::RECTANGLE, shape::CIRCLE, shape::POLYGON] {
                let points = if tool == shape::POLYGON { &star[..] } else { &star[..2] };
                for texture in [0, 1, 3, 4] {
                    let mut whole = Canvas::new(260, 260);
                    let paint = Paint { texture, color: K };
                    whole.shape(&Shape::new(tool, style, width, points), paint);
                    let mut cut = Canvas::new(70, 50);
                    cut.shape(&Shape::new(tool, style, width, points), paint);
                    assert_eq!(cut.pixels(), whole.pixels().chunks_exact(260 * 3).take(50).flat_map(|row| &row[..70 * 3]).copied().collect::<Vec<_>>(), "tool {tool}, {style:?}, {width} wide, texture {texture}");
                }
            }
        }
    }
}
#[test]
fn a_filled_star_whose_sides_cross_has_no_hole_and_an_edge_of_its_own() {
    let star = [(100, 10), (155, 180), (10, 75), (190, 75), (45, 180)];
    let blue = Paint::plain([40, 90, 230]);
    let mut c = Canvas::new(200, 200);
    c.shape(&Shape::new(shape::POLYGON, Style::Filled, 9, &star), blue);
    let at = |c: &Canvas, x: usize, y: usize| <[u8; 3]>::try_from(&c.pixels()[(y * 200 + x) * 3..][..3]).unwrap();
    assert_eq!((at(&c, 100, 110), at(&c, 100, 14), at(&c, 30, 80)), ([40, 90, 230], [40, 90, 230], [40, 90, 230]));
    assert_eq!((at(&c, 100, 170), at(&c, 30, 30)), ([255; 3], [255; 3]));
    let filled: Vec<(i32, i32)> = painted(&c).collect();
    c.shape(&Shape::new(shape::POLYGON, Style::Both, 9, &star), blue);
    let edge = canvas::textures::edge(blue);
    assert_eq!((at(&c, 100, 110), at(&c, 100, 75), at(&c, 100, 78)), ([40, 90, 230], edge, edge));
    assert!(filled.iter().all(|&(x, y)| at(&c, x as usize, y as usize) != [255; 3]));
}
/// A stroke goes to a session as one operation for each segment, so what one of spray paint costs must
/// not grow with the canvas: these took more than 4 seconds when each looked at all of its pixels.
#[test]
fn a_segment_of_spray_paint_costs_what_it_covers_on_any_canvas() {
    let paint = Paint { texture: 3, color: K };
    let mut c = Canvas::new(2048, 2048);
    let start = std::time::Instant::now();
    for i in 0..4000 { c.stroke(&[(1000 + i % 40, 1000), (1003 + i % 40, 1002)], 5, paint); }
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(1), "{took:?}");
    // It is what one that goes through all of the points paints.
    let mut whole = Canvas::new(2048, 2048);
    for i in 0..40 { whole.stroke(&[(1000 + i, 1000), (1003 + i, 1002)], 5, paint); }
    assert!(c.same(&whole));
}
#[test]
fn line_bresenham() {
    let mut c = Canvas::new(8, 8);
    c.line((0, 0), (5, 2), K);
    check(&c, ["##......", "..##....", "....##..", "........", "........", "........", "........", "........"]);
}
#[test]
fn rectangle_is_an_outline() {
    let mut c = Canvas::new(8, 8);
    c.rectangle((5, 4), (2, 1), K);
    check(&c, ["........", "..####..", "..#..#..", "..#..#..", "..####..", "........", "........", "........"]);
}
#[test]
fn circle_is_an_outline_with_integer_radius() {
    let mut c = Canvas::new(8, 8);
    c.circle((3, 3), (5, 4), K);
    check(&c, ["........", "..###...", ".#...#..", ".#...#..", ".#...#..", "..###...", "........", "........"]);
}
#[test]
fn fill_is_four_connected() {
    let mut c = Canvas::new(8, 8);
    c.rectangle((1, 1), (6, 6), K);
    c.fill((0, 0), K);
    check(&c, ["########", "########", "##....##", "##....##", "##....##", "##....##", "########", "########"]);
}
#[test]
fn digest_covers_row_major_rgb_bytes() {
    let mut c = Canvas::new(8, 8);
    c.pencil(&[(0, 0)], K);
    let mut bytes = [255u8; 192];
    bytes[..3].copy_from_slice(&K);
    assert_eq!(c.pixels(), bytes);
    assert_eq!(c.digest(), libpixcheck::sha256(&bytes));
}

#[test]
fn history_undo_redo_and_branch() {
    let mut h = canvas::History::new(Canvas::new(2, 1));
    let mut a = Canvas::new(2, 1);
    a.pencil(&[(0, 0)], K);
    h.push(a);
    let mut b = Canvas::new(2, 1);
    b.fill((0, 0), K);
    h.push(b);
    assert!(h.undo());
    assert_eq!(h.canvas().pixels(), &[1, 2, 3, 255, 255, 255]);
    assert!(h.redo());
    assert_eq!(h.canvas().pixels(), &[1, 2, 3, 1, 2, 3]);
    assert!(h.undo());
    h.push(Canvas::new(1, 1));
    assert_eq!(h.redo_depth(), 0);
    assert!(!h.redo());
}

#[test]
fn history_folds_oldest_into_base() {
    let mut h = canvas::History::new(Canvas::new(1, 1));
    for n in 0..33 {
        let mut c = Canvas::new(1, 1);
        c.fill((0, 0), [n, 0, 0]);
        h.push(c);
    }
    assert_eq!(h.undo_depth(), 32);
    for _ in 0..32 { assert!(h.undo()); }
    assert_eq!(h.canvas().pixels(), &[0, 0, 0]);
    assert!(!h.undo());
    for _ in 0..32 { assert!(h.redo()); }
    assert_eq!(h.canvas().pixels(), &[32, 0, 0]);
}

#[test]
fn preview_does_not_change_the_committed_canvas() {
    let base = Canvas::new(3, 2);
    let preview = base.preview(&[(0, 0), (2, 0)], |image, points| image.pencil(points, [0, 0, 0]));
    assert_eq!(base.pixels(), &[255; 18]);
    assert_eq!(preview.pixels(), &[0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255]);
}

#[test]
fn canvas_render_runs_preserve_pixels_and_coalesce_adjacent_colors() {
    let mut image = Canvas::new(4, 2);
    image.line((1, 0), (2, 0), [0, 0, 0]);
    let mut runs = Vec::new();
    image.each_run(None, |run| runs.push((run.x, run.y, run.width, run.color)));
    assert_eq!(runs, vec![(0,0,1,[255;3]), (1,0,2,[0;3]), (3,0,1,[255;3]), (0,1,4,[255;3])]);
}

const LAVA: Paint = Paint { texture: 9, color: [0; 3] };
fn slime(color: [u8; 3]) -> Paint { Paint { texture: 10, color } }

#[test]
fn what_moves_goes_with_the_canvas_and_leaves_with_what_covers_it() {
    let mut history = canvas::History::new(Canvas::new(60, 40));
    let white = history.canvas().digest();
    let mut image = history.canvas().clone();
    image.shape(&Shape::new(3, Style::Filled, 1, &[(5, 5), (30, 30)]), slime(K));
    assert_eq!(image.materials().unwrap().iter().filter(|&&m| m == 2).count(), 26 * 26);
    // A plain area of the same color is another picture.
    let mut plain = image.clone();
    plain.shape(&Shape::new(3, Style::Filled, 1, &[(5, 5), (30, 30)]), Paint::plain(K));
    assert!(plain.materials().is_none() && plain.pixels() == image.pixels() && !plain.same(&image) && plain.digest() != image.digest());
    history.push(image.clone());
    history.grow(80, 50);
    assert_eq!(history.canvas().materials().unwrap()[30 * 80 + 30], 2);
    assert_eq!(history.canvas().materials().unwrap()[31 * 80 + 31], 0);
    assert!(history.undo() && history.canvas().materials().is_none() && history.redo() && history.canvas().materials().is_some());
    // Whatever is drawn over it takes its place, and with the last of it the layer goes.
    image.pencil(&[(6, 6)], K);
    assert_eq!(image.materials().unwrap()[6 * 60 + 6], 0);
    image.erase(&[(0, 5), (40, 5), (40, 15), (0, 15), (0, 25), (40, 25), (40, 35), (0, 35)], 21);
    assert!(image.materials().is_none() && image.digest() == white);
}

#[test]
fn a_fill_takes_one_whole_paint_and_stops_at_another() {
    // Slime, and beside it a plain area of its color.
    let mut image = Canvas::new(60, 40);
    image.shape(&Shape::new(3, Style::Filled, 1, &[(0, 0), (29, 39)]), slime(K));
    image.shape(&Shape::new(3, Style::Filled, 1, &[(30, 0), (59, 39)]), Paint::plain(K));
    let mut other = image.clone();
    image.fill_with((10, 10), LAVA);
    assert!(image.materials().unwrap().chunks(60).all(|row| row[..30].iter().all(|&m| m == 1) && row[30..].iter().all(|&m| m == 0)));
    assert!(image.pixels()[90..180].chunks(3).all(|p| p == K));
    other.fill((40, 10), W);
    assert!(other.materials().unwrap().chunks(60).all(|row| row[..30].iter().all(|&m| m == 2)));
    // Every texture is filled again as one area, from any place in it.
    for texture in 0..TEXTURES.len() as u8 {
        for (at, color) in [((3, 3), [210, 60, 40]), ((47, 21), [255; 3]), ((31, 38), [0; 3])] {
            let mut image = Canvas::new(60, 40);
            image.shape(&Shape::new(3, Style::Filled, 1, &[(0, 0), (59, 39)]), Paint { texture, color });
            image.fill(at, [1, 200, 3]);
            assert!(image.materials().is_none() && image.pixels().chunks(3).all(|p| p == [1, 200, 3]), "{texture} from {at:?}");
        }
    }
    // The paper that shows through a stroke of crayon, chalk, or spray paint goes with it.
    for texture in 1..=3 {
        let mut image = Canvas::new(60, 40);
        image.fill((0, 0), [90, 160, 250]);
        image.stroke(&[(0, 20), (59, 20)], 11, Paint { texture, color: [210, 60, 40] });
        let blue = |image: &Canvas| image.pixels()[60 * 3 * 17..60 * 3 * 24].chunks(3).filter(|p| **p == [90, 160, 250]).count();
        assert!(blue(&image) > 0);
        image.fill_with((30, 20), LAVA);
        assert_eq!(blue(&image), 0, "{texture}");
    }
}

#[test]
fn grow_preserves_pixels_and_pads_white() {
    let mut h = canvas::History::new(Canvas::new(2, 2));
    let mut image = h.canvas().clone();
    image.pencil(&[(0, 0), (1, 1)], K);
    h.push(image);
    h.grow(4, 3);
    assert_eq!(h.canvas().pixels(), &[1,2,3,255,255,255,255,255,255,255,255,255, 255,255,255,1,2,3,255,255,255,255,255,255, 255,255,255,255,255,255,255,255,255,255,255,255]);
}

#[test]
fn shrink_then_grow_never_discards_pixels() {
    let mut image = Canvas::new(3, 2);
    image.pencil(&[(2, 1)], K);
    let mut h = canvas::History::new(image);
    h.grow(1, 1);
    h.grow(4, 3);
    assert_eq!(&h.canvas().pixels()[(4 + 2)*3..(4 + 3)*3], &K);
    assert_eq!(h.canvas().pixels().len(), 4 * 3 * 3);
}

#[test]
fn undo_and_redo_after_grow_preserve_all_states() {
    let mut h = canvas::History::new(Canvas::new(2, 2));
    let clean = h.canvas().digest();
    let mut first = h.canvas().clone();
    first.pencil(&[(1, 1)], K);
    h.push(first.clone());
    let mut second = first;
    second.pencil(&[(0, 0)], K);
    h.push(second);
    assert!(h.undo());
    let grown_clean = h.clean_after_grow(3, 3, clean).unwrap();
    h.grow(3, 3);
    assert_eq!((h.undo_depth(), h.redo_depth()), (1, 1));
    assert!(h.undo());
    assert_eq!(h.canvas().pixels(), &[255; 27]);
    assert_eq!(h.canvas().digest(), grown_clean);
    assert!(h.redo());
    assert_eq!(&h.canvas().pixels()[12..15], &K);
    assert!(h.redo());
    assert_eq!(&h.canvas().pixels()[..3], &K);
    assert_eq!(&h.canvas().pixels()[12..15], &K);
}

#[test]
fn cached_digests_and_retained_frames_follow_canvas_mutations() {
    let mut image = Canvas::new(24, 24);
    for edit in 0..9 {
        let digest = image.digest();
        let previous = image.clone();
        match edit {
            0 => image.pencil(&[(1, 1), (8, 1)], K),
            1 => image.brush(&[(10, 10)], 5, K),
            2 => image.erase(&[(10, 10)], 5),
            3 => image.line((0, 3), (8, 3), K),
            4 => image.rectangle((2, 5), (8, 9), K),
            5 => image.circle((15, 15), (18, 15), K),
            6 => image.fill((23, 23), K),
            7 => image.pixels_mut()[0..3].copy_from_slice(&[4, 5, 6]),
            _ => image.grow(25, 26),
        }
        assert_eq!(previous.digest(), digest, "shared snapshot changed at edit {edit}");
        assert_eq!(image.digest(), libpixcheck::sha256(image.pixels()), "stale digest at edit {edit}");
        assert_ne!(image.digest(), digest, "edit {edit} did not change the drawing");
        let (width, height) = image.dimensions();
        let mut rendered = if previous.dimensions() == (width, height) {
            previous.pixels().to_vec()
        } else { vec![0; width * height * 3] };
        assert!(image.render_changes(&previous, |x, y, count, color| {
            for x in x..x + count { rendered[(y * width + x) * 3..(y * width + x + 1) * 3].copy_from_slice(&color); }
        }), "retained frame skipped edit {edit}");
        assert_eq!(rendered, image.pixels());
        let mut retained = previous;
        retained.clone_from(&image);
        assert_eq!(retained.digest(), image.digest());
        assert!(!image.render_changes(&retained, |_, _, _, _| panic!("unchanged snapshot redrawn")));
    }
    let mut patch = Canvas::new(4, 4);
    let before = patch.digest();
    let preview = patch.preview(&[(0, 0)], |c, p| c.pencil(p, [7, 8, 9]));
    patch.clone_from(&preview);
    assert_ne!(patch.digest(), before);
    assert_eq!(patch.digest(), libpixcheck::sha256(patch.pixels()));
    let mut history = canvas::History::new(image);
    let clean = history.canvas().digest();
    let mut next = history.canvas().clone();
    next.pencil(&[(0, 0)], W);
    history.push(next);
    assert_eq!(history.canvas().digest(), libpixcheck::sha256(history.canvas().pixels()));
    assert!(history.undo());
    assert_eq!(history.canvas().digest(), clean);
    assert!(history.redo());
    assert_eq!(history.canvas().digest(), libpixcheck::sha256(history.canvas().pixels()));
}
