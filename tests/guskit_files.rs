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
use scene::Drawing;

#[test]
fn bmp_and_png_round_trip_exact_rgb() {
    let mut canvas = Canvas::new(3, 2);
    let white = canvas.digest();
    canvas.pencil(&[(0, 0)], [1, 2, 3]);
    canvas.pencil(&[(2, 1)], [17, 42, 201]);
    assert_ne!(canvas.digest(), white);
    let canvas = Drawing::from(canvas);
    for name in ["drawing.bmp", "drawing.png"] {
        let bytes = files::encode(name, &canvas, 3, 2).unwrap();
        let (opened, message) = files::decode(name, &bytes, 3, 2).unwrap();
        assert_eq!(opened.pixels(), canvas.pixels());
        assert_eq!(opened.digest(), canvas.digest());
        assert_eq!(opened.digest(), libpixcheck::sha256(opened.pixels()));
        assert!(message.is_none());
    }
}

#[test]
fn crop_and_pad_top_left() {
    let mut source = Canvas::new(3, 2);
    source.pencil(&[(0, 0)], [1, 2, 3]);
    source.pencil(&[(1, 1)], [4, 5, 6]);
    let bytes = files::encode("x.png", &source.into(), 3, 2).unwrap();
    let (crop, message) = files::decode("x.png", &bytes, 2, 1).unwrap();
    assert_eq!(crop.pixels(), &[1, 2, 3, 255, 255, 255]);
    assert_eq!(message.as_deref(), Some("cropped from 3x2"));
    let (pad, message) = files::decode("x.png", &bytes, 4, 3).unwrap();
    assert_eq!(pad.pixels(), &[1,2,3, 255,255,255, 255,255,255, 255,255,255, 255,255,255, 4,5,6, 255,255,255, 255,255,255, 255,255,255, 255,255,255, 255,255,255, 255,255,255]);
    assert!(message.is_none());
}

#[test]
fn malformed_and_unknown_formats_are_rejected() {
    for name in ["x.bmp", "x.png", "x.gif"] {
        assert!(files::decode(name, b"not an image", 2, 2).is_err());
    }
    assert!(files::encode("x.gif", &Drawing::new(2, 2), 2, 2).is_err());
}

fn lava_and_slime() -> Drawing {
    let mut canvas = Canvas::new(90, 50);
    canvas.shape(&canvas::shape::Shape::new(4, canvas::shape::Style::Filled, 1, &[(20, 25), (35, 25)]), Paint { texture: 9, color: [7; 3] });
    canvas.stroke(&[(50, 10), (88, 45)], 11, Paint { texture: 10, color: [250, 240, 30] });
    canvas.shape(&canvas::shape::Shape::new(3, canvas::shape::Style::Filled, 1, &[(60, 2), (80, 12)]), Paint { texture: 4, color: [180, 60, 40] });
    canvas.into()
}

/// Where a chunk of that name begins, with the four bytes of its length, and where it ends.
fn chunk(png: &[u8], name: &[u8; 4]) -> Option<std::ops::Range<usize>> {
    let at = png.windows(4).position(|w| w == name)? - 4;
    Some(at..at + 12 + u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize)
}
/// The file with that chunk's body changed, under the right checksum.
fn with(png: &[u8], name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let (at, chunk) = (chunk(png, name).unwrap(), [name, body].concat());
    [&png[..at.start], &(body.len() as u32).to_be_bytes(), &chunk, &libimg::crc::crc32(&chunk).to_be_bytes(), &png[at.end..]].concat()
}

/// What was drawn can be taken again after a save and an Open. Every other program sees a picture; and when one has
/// changed the picture, or the chunk is damaged, the picture opens with nothing to take on it but what is drawn anew.
#[test]
fn a_png_keeps_what_was_drawn_and_a_damaged_or_foreign_chunk_leaves_the_picture() {
    let slime = Paint { texture: 10, color: [40, 200, 60] };
    let mut drawing = Drawing::new(90, 50);
    for op in [ops::shape(3, 3, Some(Paint::plain([9; 3])), Some(slime), &[(10, 10), (40, 35)]), ops::stroke(5, Paint::plain([200, 0, 0]), &[(30, 20), (70, 45)]), ops::erase(4, &[(20, 0), (20, 49)])] { drawing.act_alone(&op); }
    let png = files::encode("x.png", &drawing, 90, 50).unwrap();
    assert!(chunk(&png, b"gkOB").unwrap().len() < 200);
    let mut opened = files::decode("x.png", &png, 0, 0).unwrap().0;
    let id = opened.shows((12, 14), 0).unwrap();
    let area = opened.thing(id).unwrap().place();
    // It goes on where it was: what lay under it is white again, and what was erased from it stays so.
    for d in [&mut opened, &mut drawing] { d.settle(); d.act_alone(&ops::place(id, area.moved((40, 8)), (40, 8))); }
    assert!(opened.same(&drawing) && opened.color(12, 14) == [255; 3] && opened.color(60, 25) == [255; 3] && opened.shows((52, 22), 0) == Some(id));

    let still = files::decode("x.png", &png, 0, 0).unwrap().0.still();
    let body = png[chunk(&png, b"gkOB").unwrap()][8..].split_last_chunk::<4>().unwrap().0.to_vec();
    let moves = |file: &[u8]| { let d = files::decode("x.png", file, 0, 0).unwrap().0; (d.still() == still, d.materials().is_some(), d.shows((12, 14), 0).is_some()) };
    assert_eq!(moves(&with(&png, b"gkOB", &body)), (true, true, true));
    let mut bad = vec![Vec::new(), body[..body.len() - 1].to_vec(), [&body[..], &[0]].concat()];
    for (at, to) in [(0, 2), (2, body[2] ^ 1)] { let mut b = body.clone(); b[at] = to; bad.push(b); }
    for body in bad { assert_eq!(moves(&with(&png, b"gkOB", &body)), (true, true, false)); }
    // Whatever is in it, it opens as a drawing with that picture.
    for at in 5..body.len() { for flip in [1, 0x80, 0xff] {
        let mut body = body.clone();
        body[at] ^= flip;
        assert!(moves(&with(&png, b"gkOB", &body)).0, "{at}, {flip}");
    } }
    // The chunks of one picture in another, as a program leaves them there that knows no better.
    let other = files::encode("x.png", &Drawing::new(90, 50), 90, 50).unwrap();
    let end = other.len() - 12;
    let mixed = [&other[..end], &png[chunk(&png, b"gkMT").unwrap()], &png[chunk(&png, b"gkOB").unwrap()], &other[end..]].concat();
    let mixed = files::decode("x.png", &mixed, 0, 0).unwrap().0;
    assert!(mixed.is_blank() && !mixed.has_things());
}

/// A window can be larger than a photo may be. What was drawn there opens again, also when all of it is paper.
#[test]
fn a_drawing_with_more_pixels_than_a_photo_may_have_opens_again() {
    let mut page = Canvas::new(3000, 1600);
    page.pencil(&[(2, 3), (2900, 1500)], [1, 2, 3]);
    let mut shapes = Drawing::new(3000, 1600);
    shapes.act_alone(&ops::shape(3, 5, None, Some(Paint::plain([200, 0, 0])), &[(100, 100), (2900, 1500)]));
    for drawing in [Drawing::from(page), shapes] {
        let png = files::encode("x.png", &drawing, 3000, 1600).unwrap();
        let opened = files::decode("x.png", &png, 0, 0).unwrap().0;
        assert!(opened.same(&drawing) && opened.state() == drawing.state());
        // Another program's picture of that size has no chunk of ours.
        let ours = chunk(&png, b"gkOB").unwrap();
        let photo = [&png[..ours.start], &png[ours.end..]].concat();
        assert!(files::decode("x.png", &photo, 0, 0).err().unwrap().contains("document memory limit"));
    }
}

#[test]
fn a_png_brings_the_movement_back_and_every_other_program_sees_a_picture() {
    let canvas = lava_and_slime();
    let png = files::encode("x.png", &canvas, 90, 50).unwrap();
    assert!(files::decode("x.png", &png, 0, 0).unwrap().0.same(&canvas));
    // An opener that crops it, or shows it on a larger canvas, takes the layer along.
    let (larger, _) = files::decode("x.png", &png, 100, 60).unwrap();
    assert!(larger.dimensions() == (100, 60) && larger.materials().unwrap().chunks_exact(100).take(50).flat_map(|row| &row[..90]).eq(canvas.materials().unwrap()));
    // Without the chunk it is the still picture, as a BMP is.
    let still = canvas.still();
    assert!(still != canvas.pixels() && libimg::png::decode(&png).unwrap().pixels.chunks(4).flat_map(|p| [p[2], p[1], p[0]]).eq(still.iter().copied()));
    let (bmp, _) = files::decode("x.bmp", &files::encode("x.bmp", &canvas, 90, 50).unwrap(), 0, 0).unwrap();
    assert!(bmp.materials().is_none() && bmp.pixels() == still);
}

#[test]
fn a_damaged_chunk_is_left_out_and_the_still_picture_opens() {
    let canvas = lava_and_slime();
    let png = files::encode("x.png", &canvas, 90, 50).unwrap();
    let at = png.windows(4).position(|w| w == b"gkMT").unwrap();
    let length = u32::from_be_bytes(png[at - 4..at].try_into().unwrap()) as usize;
    // The file with another chunk of ours, which has the right checksum.
    let with = |body: Vec<u8>| {
        let chunk = [b"gkMT".to_vec(), body].concat();
        [&png[..at - 4], &(chunk.len() as u32 - 4).to_be_bytes(), &chunk, &libimg::crc::crc32(&chunk).to_be_bytes(), &png[at + 4 + length + 4..]].concat()
    };
    let body = png[at + 4..at + 4 + length].to_vec();
    assert!(files::decode("x.png", &with(body.clone()), 0, 0).unwrap().0.same(&canvas));
    let changed = |i: usize, to: u8| { let mut b = body.clone(); b[i] = to; b };
    let mut bad = vec![
        with(Vec::new()), with(changed(0, 2)), with(changed(4, 91)), with(changed(12, body[12] ^ 1)),
        // The first run: a number that is no material, and one with more pixels than there are.
        with(changed(13, 77)), with(changed(14, 255)), with(changed(17, 0)),
        with(body[..length - 3].to_vec()), with([body.clone(), vec![0, 0, 0, 0, 1]].concat()),
    ];
    // Damage on the disk, which its checksum shows.
    let mut torn = png.clone();
    torn[at + 30] ^= 8;
    bad.push(torn);
    for (i, file) in bad.into_iter().enumerate() {
        let opened = files::decode("x.png", &file, 0, 0).unwrap_or_else(|e| panic!("{i}: {e}")).0;
        assert!(opened.materials().is_none() && opened.pixels() == canvas.still(), "{i}");
    }
    // A file cut off anywhere is refused or opens, and never panics.
    for end in (0..png.len()).step_by(7) { let _ = files::decode("x.png", &png[..end], 0, 0); }
}
