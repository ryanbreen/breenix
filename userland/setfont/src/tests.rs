use super::*;

#[test]
fn psf1_extended_slots_aliases_and_sequences() {
    let mut data = vec![0x36, 4, 5, 2];
    data.resize(4 + 512 * 2, 0);
    data[1027] = 0xaa;
    for _ in 0..511 {
        data.extend([255, 255]);
    }
    for u in [65u16, 66, 0xfffe, 65, 66, 0xffff] {
        data.extend(u.to_le_bytes());
    }
    let font = decode(&data).unwrap();
    assert_eq!(font.map, [[65, 511], [66, 511]]);
    assert_eq!(font.rows[511][1], 0xaa);
    assert_eq!(decode(&encode(&font, true).unwrap()).unwrap(), font);
    assert!(decode(&data[..data.len() - 1]).is_err());
}

#[test]
fn raw_height_and_map_validation() {
    let mut raw = vec![0; 256 * 14];
    raw[14] = 0xaa;
    let font = decode(&raw).unwrap();
    assert_eq!(font.height, 14);
    assert_eq!(font.rows[1][0], 0xaa);
    assert_eq!(
        text_map(b"0x41 U+0041 U+0391 # \xff\n", 256).unwrap(),
        [[65, 65], [913, 65]]
    );
    assert!(text_map(b"256 U+0041", 256).is_err());
    assert!(text_map(b"0 U+0041\n1 U+0041", 256).is_err());
}

#[test]
fn text_map_numeric_aliases() {
    assert_eq!(
        text_map(b"65 65 0102\n0x41 0x391\n", 256).unwrap(),
        [[65, 65], [66, 65], [913, 65]]
    );
}

#[test]
fn text_map_skips_sequences_but_checks_their_syntax() {
    assert_eq!(
        text_map(b"0x41 U+0041 U+0041,U+0301 66,67 0x391\n", 256).unwrap(),
        [[65, 65], [913, 65]]
    );
    assert!(text_map(b"65 U+0041,invalid", 256).is_err());
    assert!(text_map(b"65 65,", 256).is_err());
}

#[test]
fn builtin_save_restores_custom_map() {
    let font = Font {
        map: vec![[0x2603, 300]],
        ..Font::default()
    };
    assert_eq!(decode(&encode(&font, true).unwrap()).unwrap(), font);
    assert_eq!(
        decode(&encode(&font, false).unwrap()).unwrap(),
        Font::default()
    );
}
