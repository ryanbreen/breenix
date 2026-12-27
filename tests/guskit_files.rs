#![allow(dead_code)]
extern crate alloc;
#[path = "../userspace/programs/src/guskit/canvas.rs"]
mod canvas;
#[path = "../userspace/programs/src/guskit/files.rs"]
mod files;
#[path = "../userspace/programs/src/guskit/scene.rs"]
mod scene;
#[path = "fixtures/guskit_ops.rs"]
mod ops;
use canvas::{textures::Paint, Canvas};
use files::{Look, Picture};
use libcollab::wire::Area;
use scene::Drawing;

const RED: Paint = Paint { texture: 0, color: [200, 0, 0] };
const SLIME: Paint = Paint { texture: 10, color: [40, 200, 60] };
const LAVA: Paint = Paint { texture: 9, color: [7; 3] };
const LOOK: Look = Look { at: (-30, 12), zoom: 300 };
fn drawing(ops: impl IntoIterator<Item = libcollab::wire::DrawOp>) -> Drawing { let mut d = Drawing::default(); for op in ops { d.act_alone(&op); } d }
fn encode(drawing: &Drawing) -> Vec<u8> { files::encode("x.png", drawing, LOOK, Picture::Whole).unwrap() }
fn decode(png: &[u8]) -> Drawing { files::decode("x.png", png).unwrap().drawing }
/// What every other program sees of a PNG: its size and its RGB pixels.
fn seen(png: &[u8]) -> ((usize, usize), Vec<u8>) {
    let image = libimg::png::decode(png).unwrap();
    ((image.width as usize, image.height as usize), image.pixels.chunks(4).flat_map(|p| [p[2], p[1], p[0]]).collect())
}
/// Slime with an outline, lava, and a line through them, on both sides of the middle, with a strip erased.
fn moving() -> Drawing {
    drawing([ops::shape(3, 3, Some(Paint::plain([9; 3])), Some(SLIME), &[(-40, -15), (-10, 10)]), ops::shape(4, 1, None, Some(LAVA), &[(20, 5), (30, 5)]), ops::stroke(5, RED, &[(-20, -5), (20, 20)]), ops::erase(4, &[(-30, -25), (-30, 24)])])
}

/// The picture is exactly what is drawn, in both formats, and a picture from elsewhere opens as one thing with paper round
/// it, which moves.
#[test]
fn a_picture_is_the_used_rectangle_and_comes_back_as_a_thing() {
    let drawn = drawing([ops::stroke(1, RED, &[(-5, 3)]), ops::stroke(3, Paint::plain([17, 42, 201]), &[(20, 40), (30, 40)])]);
    let used = Area::new(-5, 3, 37, 39);
    assert_eq!(drawn.used(), Some(used));
    let png = encode(&drawn);
    assert_eq!(seen(&png), ((37, 39), drawn.part(used).pixels().to_vec()));
    let bmp = files::encode("x.bmp", &drawn, LOOK, Picture::Whole).unwrap();
    let opened = files::decode("x.bmp", &bmp).unwrap();
    assert!(opened.look.is_none() && opened.drawing.used() == Some(Area::new(0, 0, 37, 39)));
    let mut opened = opened.drawing;
    assert_eq!(opened.part(Area::new(0, 0, 37, 39)).pixels(), drawn.part(used).pixels());
    let id = opened.shows((0, 0), 0).unwrap();
    opened.act_alone(&ops::place(id, Area::new(-900, 70, 37, 39), (-900, 70)));
    assert_eq!((opened.used(), opened.part(Area::new(-900, 70, 37, 39)).pixels()), (Some(Area::new(-900, 70, 37, 39)), drawn.part(used).pixels()));
    assert_eq!(opened.part(Area::new(0, 0, 1, 1)).pixels(), [255; 3]);
}

#[test]
fn malformed_unknown_and_empty_are_refused() {
    for name in ["x.bmp", "x.png", "x.gif"] { assert!(files::decode(name, b"not an image").is_err()); }
    assert!(files::encode("x.gif", &moving(), LOOK, Picture::Whole).is_err());
    for name in ["x.bmp", "x.png"] { assert_eq!(files::encode(name, &Drawing::default(), LOOK, Picture::Smaller), Err(files::Error::Empty)); }
}

/// Where a chunk of that name begins, with the four bytes of its length, and where it ends.
fn chunk(png: &[u8], name: &[u8; 4]) -> Option<std::ops::Range<usize>> {
    let at = png.windows(4).position(|w| w == name)? - 4;
    Some(at..at + 12 + u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize)
}
fn body(png: &[u8], name: &[u8; 4]) -> Vec<u8> { let at = chunk(png, name).unwrap(); png[at.start + 8..at.end - 4].to_vec() }
/// The file with that chunk's body changed, under the right checksum.
fn with(png: &[u8], name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let (at, chunk) = (chunk(png, name).unwrap(), [name, body].concat());
    [&png[..at.start], &(body.len() as u32).to_be_bytes(), &chunk, &libimg::crc::crc32(&chunk).to_be_bytes(), &png[at.end..]].concat()
}

/// What was drawn can be taken again after a save and an Open, at its place, with the view on it. Every other program sees
/// a picture; and when one has changed the picture, or the chunk is damaged, the picture opens as a single thing.
#[test]
fn a_png_keeps_what_was_drawn_and_a_damaged_or_foreign_chunk_leaves_the_picture() {
    let mut drawing = moving();
    let png = encode(&drawing);
    assert!(chunk(&png, b"gkOB").unwrap().len() < 200);
    let opened = files::decode("x.png", &png).unwrap();
    assert_eq!(opened.look, Some(LOOK));
    let mut opened = opened.drawing;
    let used = drawing.used().unwrap();
    assert!(opened.used() == Some(used) && opened.moves() && opened.part(used).same(&drawing.part(used)));
    let id = opened.shows((-35, -10), 0).unwrap();
    let area = opened.thing(id).unwrap().place();
    // It goes on where it was: what lay under it is white again, and what was erased from it stays so.
    for d in [&mut opened, &mut drawing] { d.settle(); d.act_alone(&ops::place(id, area.moved((40, -80)), (40, -80))); }
    let round = drawing.used().unwrap();
    assert!(opened.state() == drawing.state() && opened.part(round).same(&drawing.part(round)));
    assert_eq!((opened.part(Area::new(-35, -10, 1, 1)).pixels(), opened.part(Area::new(10, -90, 1, 1)).pixels()), (&[255; 3][..], &[255; 3][..]));

    let still = seen(&png);
    let body = body(&png, b"gkOB");
    let opens = |file: &[u8]| { let d = decode(file); let used = d.used().unwrap(); (((used.w as usize, used.h as usize), d.part(used).still()) == still, d.moves()) };
    assert_eq!(opens(&with(&png, b"gkOB", &body)), (true, true));
    let mut bad = vec![Vec::new(), body[..body.len() - 1].to_vec(), [&body[..], &[0]].concat()];
    for (at, to) in [(0, 3), (3, body[3] ^ 1)] { let mut b = body.clone(); b[at] = to; bad.push(b); }
    for body in bad { assert_eq!(opens(&with(&png, b"gkOB", &body)), (true, false)); }
    // Damage on the disk, which its checksum shows, and a file that was cut off.
    let mut torn = png.clone();
    torn[chunk(&png, b"gkOB").unwrap().start + 30] ^= 8;
    assert_eq!(opens(&torn), (true, false));
    for end in (0..png.len()).step_by(7) { let _ = files::decode("x.png", &png[..end]); }
    // The chunk of one picture in another, as a program leaves it there that knows no better.
    let other = encode(&self::drawing([ops::stroke(9, RED, &[(0, 0), (40, 9)])]));
    let mixed = with(&other, b"gkOB", &body);
    assert!(!decode(&mixed).moves() && seen(&mixed) == seen(&other));
    // Whatever is in it, some drawing opens.
    for at in 18..body.len() { for flip in [1, 0x80, 0xff] {
        let mut body = body.clone();
        body[at] ^= flip;
        let _ = decode(&with(&png, b"gkOB", &body));
    } }
}

/// The largest picture that is written opens again, also when all of it is paper; and a photo of that size opens too.
#[test]
fn the_largest_picture_that_is_written_opens_again() {
    let mut page = Canvas::new(4096, 4096);
    page.pencil(&[(0, 0), (4095, 4095)], [1, 2, 3]);
    let paper = Drawing::on_paper(&page);
    let shape = drawing([ops::shape(3, 5, None, Some(Paint::plain([200, 0, 0])), &[(100, 100), (16_483, 1123)])]);
    for (drawing, size) in [(paper, (4096, 4096)), (shape, (16_384, 1024))] {
        let png = encode(&drawing);
        assert_eq!(seen(&png).0, size);
        let opened = decode(&png);
        assert!(opened.state() == drawing.state());
        let ours = chunk(&png, b"gkOB").unwrap();
        let photo = decode(&[&png[..ours.start], &png[ours.end..]].concat());
        assert_eq!(photo.used().map(|a| (a.w as usize, a.h as usize)), Some(size));
    }
}

/// A file of the Gus Kit before the endless canvas, and one of an older one that knew no things, open as they were: a
/// picture's worth of colored paper, with white round it now, and what can be taken can be taken still.
#[test]
fn files_of_before_open_as_they_were() {
    let png = include_bytes!("fixtures/guskit_before.png");
    let whole = Area::new(0, 0, 90, 50);
    let mut same = drawing([
        ops::shape(3, 3, Some(Paint::plain([9; 3])), Some(SLIME), &[(10, 10), (40, 35)]), ops::stroke(5, RED, &[(30, 20), (70, 45)]),
        ops::erase(4, &[(20, 0), (20, 49)]), ops::fill((80, 5), Paint::plain([120, 170, 250])),
    ]);
    let opened = files::decode("cat.png", png).unwrap();
    assert_eq!(opened.look, Some(Look { at: (45, 25), zoom: 256 }));
    let mut opened = opened.drawing;
    assert!(opened.used() == Some(whole) && opened.part(whole).same(&same.part(whole)));
    assert_eq!((opened.part(Area::new(90, 0, 1, 1)).pixels(), opened.part(Area::new(-1, 0, 1, 1)).pixels()), (&[255; 3][..], &[255; 3][..]));
    let id = opened.shows((12, 30), 0).unwrap();
    let place = opened.thing(id).unwrap().place();
    let as_drawn = opened.part(whole);
    for d in [&mut opened, &mut same] { d.settle(); d.act_alone(&ops::place(id, place.moved((30, 5)), (30, 5))); }
    assert!(opened.part(whole).same(&same.part(whole)), "the slime moved, and the paper under it is blue");
    // Saved again, it is a file of now.
    let again = decode(&encode(&opened));
    let used = opened.used().unwrap();
    assert!(again.state() == opened.state() && again.part(used).same(&opened.part(used)));

    let at = chunk(png, b"gkOB").unwrap();
    let older = [&png[..at.start], &png[at.end..]].concat();
    let flat = decode(&older);
    assert!(flat.moves() && flat.used() == Some(whole) && flat.shows((12, 30), 0).is_none());
    // Slime is greener than in the picture in the file, which is from before that. All the rest is as it is there.
    let (now, there, slime) = (flat.part(whole).still(), seen(png).1, as_drawn.materials().unwrap());
    assert_eq!(now, as_drawn.still());
    assert!((0..slime.len()).all(|i| slime[i] != 0 || now[i * 3..i * 3 + 3] == there[i * 3..i * 3 + 3]));
    // Its chunk with a run or a sum that is wrong is left out, and the still picture opens.
    let body = body(&older, b"gkMT");
    let changed = |i: usize, to: u8| { let mut b = body.clone(); b[i] = to; b };
    for body in [Vec::new(), changed(0, 2), changed(4, 91), changed(12, body[12] ^ 1), changed(13, 77), changed(14, 255), body[..body.len() - 3].to_vec(), [&body[..], &[0, 0, 0, 0, 1]].concat()] {
        let still = decode(&with(&older, b"gkMT", &body));
        assert!(!still.moves() && still.used() == Some(whole) && still.part(whole).pixels() == seen(png).1);
    }
}

/// Paper in a color of its own fills what lies between, also with nothing on it, and comes back without an end.
#[test]
fn the_paper_fills_what_lies_between_and_comes_back() {
    for paper in [Paint::plain([120, 170, 250]), LAVA] {
        let bare = drawing([ops::fill((0, 0), paper)]);
        let dots = drawing([ops::stroke(1, RED, &[(-50, 0)]), ops::stroke(1, RED, &[(49, 9)]), ops::fill((0, 0), paper)]);
        for (d, size) in [(bare, (640, 400)), (dots, (100, 10))] {
            let png = encode(&d);
            assert_eq!(seen(&png).0, size);
            let opened = decode(&png);
            assert!(opened.state() == d.state() && opened.moves() == (paper == LAVA));
            let far = Area::new(5_000_000, -3_000_000, 40, 40);
            assert!(opened.part(far).same(&d.part(far)) && opened.part(far).still() != vec![255; 4800]);
        }
    }
}
/// The copy of unsaved work has a small picture, which costs little for a large drawing, and all of the drawing beside it.
#[test]
fn a_copy_has_a_small_picture_and_all_of_the_drawing() {
    let lava = |i: i32| ops::stroke(9, Paint { texture: 9, color: [232, 84, 20] }, &[(0, i * 90), (4000, i * 90 + 40)]);
    let large = drawing((0..30).map(lava));
    let start = std::time::Instant::now();
    let png = files::encode("copy.png", &large, LOOK, Picture::Small).unwrap();
    println!("a copy of a drawing of {:?}: {} KiB in {:?}", large.used().unwrap(), png.len() >> 10, start.elapsed());
    let ((w, h), _) = seen(&png);
    assert!((512..=1024).contains(&w) && h <= 1024 && png.len() < 2 << 20, "{w} by {h}, {} bytes", png.len());
    assert!(files::decode("copy.png", &png).unwrap().drawing.state() == large.state());
}
/// A smaller picture has the first and the last of what is drawn, wherever a pixel of it starts.
#[test]
fn a_smaller_picture_has_both_ends() {
    for (left, right) in [(1, 16_386), (0, 16_385), (-3, 16_384), (-16_385, 1)] {
        let png = files::encode("x.png", &drawing([left, right].map(|x| ops::stroke(1, RED, &[(x, 0)]))), LOOK, Picture::Smaller).unwrap();
        let ((w, h), pixels) = seen(&png);
        let shows = |x: usize| (0..h).any(|y| pixels[(y * w + x) * 3..][..3] != [255; 3]);
        assert!(shows(0) && shows(w - 1) && w <= 16_384, "{left} to {right}: {w} by {h}");
    }
}
