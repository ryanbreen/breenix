use bu_xz::{decode, encode, Format, Meter, Options, MIB};

#[test]
fn reference_sizes() {
    let data = include_bytes!("../../../xz/suite/inputs/encode-6.in");
    // bcapture --linux, xz-utils 5.8.1, identical input and presets.
    for (format, sizes) in [
        (Format::Xz, [376, 380, 380, 380]),
        (Format::Lzma, [327, 326, 326, 325]),
    ] {
        for ((level, extreme), limit) in [(0, false), (6, false), (9, false), (9, true)]
            .into_iter()
            .zip(sizes)
        {
            let mut out = Vec::new();
            encode(
                &data[..],
                &mut out,
                Options {
                    format,
                    level,
                    extreme,
                    ..Options::default()
                },
            )
            .unwrap();
            assert!(
                out.len() * 100 <= limit * 102,
                "{format:?} -{level} extreme={extreme}: {}",
                out.len()
            );
        }
    }
}

#[test]
fn raw_to_compressed_and_back() {
    let mut seed = 7u32;
    let noise: Vec<u8> = (0..MIB)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect();
    let mut input = noise.clone();
    input.extend_from_slice(&noise[..2048].repeat(128));
    input.extend_from_slice(&noise);
    for (format, threads) in [(Format::Xz, 2), (Format::Xz, 1), (Format::Lzma, 1)] {
        let mut frame = vec![];
        let opt = Options {
            format,
            threads,
            level: 0,
            ..Options::default()
        };
        encode(input.as_slice(), &mut frame, opt).unwrap();
        let mut restored = vec![];
        decode(frame.as_slice(), &mut restored, opt, &mut Meter::default()).unwrap();
        assert_eq!(restored.len(), input.len());
        assert!(restored == input);
    }
}

#[test]
fn limits_and_bad_index() {
    let frame = include_bytes!("../../../xz/suite/inputs/crc64.in");
    let mut meter = Meter::new(15);
    let mut out = vec![];
    assert!(decode(&frame[..], &mut out, Options::default(), &mut meter).is_err());
    assert!(out.is_empty());
    let mut bad = frame.to_vec();
    let footer = bad.len() - 12;
    let index = footer
        - 4 * (1 + u32::from_le_bytes(bad[footer + 4..footer + 8].try_into().unwrap()) as usize);
    bad[index + 2] ^= 1;
    let crc = bu_crc::crc32(0, &bad[index..footer - 4]);
    bad[footer - 4..footer].copy_from_slice(&crc.to_le_bytes());
    assert!(decode(
        bad.as_slice(),
        &mut out,
        Options::default(),
        &mut Meter::default()
    )
    .is_err());
    assert_eq!(
        out.len(),
        include_bytes!("../../../xz/suite/inputs/encode-6.in").len()
    );
}
