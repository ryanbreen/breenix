use libimg_encode::encode;

fn no_more() -> Vec<([u8; 4], Vec<u8>)> { Vec::new() }
/// A picture that is written in strips of any height opens as the pixels that were given, with a pattern or without one,
/// and takes no more than these do.
#[test]
fn strips_make_the_picture_that_was_given() {
    let (w, h) = (301usize, 97usize);
    let mut seed = 7u32;
    let plain: Vec<u8> = (0..w * h).flat_map(|i| if (i / w) % 40 < 30 { [255, 255, 255] } else { [(i % w) as u8, 9, 200] }).collect();
    let wild: Vec<u8> = (0..w * h * 3).map(|_| { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed as u8 }).collect();
    for (rgb, most) in [(&plain, 12_000), (&wild, (w * 3 + 1) * h + 1_000)] {
        for strip in [1, 7, 64, 97] {
            let rows = || rgb.chunks(strip * w * 3).map(<[u8]>::to_vec);
            assert!(encode((w as u32, h as u32, rows().chain([rgb[..w * 3].to_vec()]), no_more)).is_err(), "a row too many");
            assert!(encode((w as u32, h as u32 + 1, rows(), no_more)).is_err(), "a row too few");
            let file = encode((w as u32, h as u32, rows(), || vec![(*b"gkXX", b"more".to_vec())])).unwrap();
            assert!(strip == 1 || file.len() < most, "{strip}: {}", file.len());
            let image = libimg::png::decode(&file).unwrap();
            assert_eq!((image.width as usize, image.height as usize), (w, h));
            assert!(image.pixels.chunks_exact(4).zip(rgb.chunks_exact(3)).all(|(a, b)| a == [b[2], b[1], b[0], 255]));
        }
    }
    for (w, h) in [(16_385, 1), (16_384, 1_025)] { assert!(encode((w, h, std::iter::empty(), no_more)).is_err()); }
}
