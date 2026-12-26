#[allow(dead_code)]
#[path = "../userspace/programs/src/guskit/canvas.rs"]
mod canvas;
#[path = "../userspace/programs/src/guskit/files.rs"]
mod files;
use canvas::Canvas;

#[test]
fn bmp_and_png_round_trip_exact_rgb() {
    let mut canvas = Canvas::new(3, 2);
    let white = canvas.digest();
    canvas.pencil(&[(0, 0)], [1, 2, 3]);
    canvas.pencil(&[(2, 1)], [17, 42, 201]);
    assert_ne!(canvas.digest(), white);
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
    let bytes = files::encode("x.png", &source, 3, 2).unwrap();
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
    assert!(files::encode("x.gif", &Canvas::new(2, 2), 2, 2).is_err());
}

fn lava_and_slime() -> Canvas {
    use canvas::textures::Paint;
    let mut canvas = Canvas::new(90, 50);
    canvas.shape(&canvas::shape::Shape::new(4, canvas::shape::Style::Filled, 1, &[(20, 25), (35, 25)]), Paint { texture: 9, color: [7; 3] });
    canvas.stroke(&[(50, 10), (88, 45)], 11, Paint { texture: 10, color: [250, 240, 30] });
    canvas.shape(&canvas::shape::Shape::new(3, canvas::shape::Style::Filled, 1, &[(60, 2), (80, 12)]), Paint { texture: 4, color: [180, 60, 40] });
    canvas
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
