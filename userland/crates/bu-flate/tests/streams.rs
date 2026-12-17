use bu_flate::{decode, encode, Format, Work};
use std::io::{BufReader, Cursor};

#[test]
fn framing_and_block_boundaries() {
    let source = include_bytes!("../../../gunzip/suite/golden/dynamic.out");
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        for data in [&[][..], &source[..65535], &source[..]] {
            let mut encoded = Vec::new();
            encode(&mut &data[..], &mut encoded, format, 6, None, 0).unwrap();
            let mut output = Vec::new();
            let mut input = BufReader::with_capacity(1, Cursor::new(&encoded));
            decode(&mut input, &mut output, format, &mut Work::default()).unwrap();
            assert_eq!(output.as_slice(), data);
            if format != Format::Raw {
                *encoded.last_mut().unwrap() ^= 1;
                assert!(decode(
                    &mut encoded.as_slice(),
                    &mut std::io::sink(),
                    format,
                    &mut Work::default()
                )
                .is_err());
            }
        }
    }
}

#[test]
fn bad_blocks_dictionary_and_budget() {
    for data in [&[7][..], &[1, 1, 0, 0, 0, 0], &[3, 2, 0], &[5, 0, 0, 0, 0]] {
        assert!(decode(
            &mut &data[..],
            &mut Vec::new(),
            Format::Raw,
            &mut Work::default()
        )
        .is_err());
    }
    let mut dict = &[0x78, 0x20, 0, 0, 0, 1, 3, 0, 0, 0, 0, 1][..];
    assert!(decode(
        &mut dict,
        &mut Vec::new(),
        Format::Zlib,
        &mut Work::default()
    )
    .is_err());
    let mut data = &include_bytes!("../../../gunzip/suite/inputs/dynamic.in")[..];
    assert!(decode(
        &mut data,
        &mut Vec::new(),
        Format::Gzip,
        &mut Work::limited(64)
    )
    .is_err());
}

#[test]
fn reference_sizes_and_level_headers() {
    // bcapture --linux gzip -nc -1 through -9 on level1.in, gzip 1.13.
    let sizes = [1990, 1990, 1990, 2075, 2075, 1552, 1061, 1021, 1021];
    let data = include_bytes!("../../../gzip/suite/inputs/level1.in");
    for level in 1..=9 {
        let mut encoded = Vec::new();
        encode(&mut &data[..], &mut encoded, Format::Gzip, level, None, 0).unwrap();
        let budget = if level == 1 { 105 } else { 102 };
        assert!(
            encoded.len() * 100 <= sizes[level as usize - 1] * budget,
            "level {level} size {}",
            encoded.len()
        );
        assert_eq!(
            encoded[8],
            match level {
                1 => 4,
                9 => 2,
                _ => 0,
            }
        );
        assert_eq!(
            &encoded[encoded.len() - 8..],
            &include_bytes!("../../../gunzip/suite/inputs/dynamic.in")[1544..]
        );
    }
}
