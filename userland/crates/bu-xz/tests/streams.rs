use bu_xz::{decode, encode, Format, Meter, Options, MIB};

#[test]
fn idle_at_packet_or_block_boundary() {
    use std::io::{self, BufWriter, Read};

    // Timed reports one timeout, then waits for the next byte.
    struct Pause(bool);
    impl Read for Pause {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            if std::mem::take(&mut self.0) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            Ok(0)
        }
    }
    let mut bytes = vec![42; 2 * MIB];
    bytes.extend_from_slice(b"tail");
    for block_size in [0, 2 * MIB] {
        let (head, tail) = bytes.split_at(2 * MIB);
        let input = head.chain(Pause(true)).chain(tail);
        let opt = Options {
            level: 0,
            threads: 1,
            block_size,
            ..Options::default()
        };
        let mut out = BufWriter::with_capacity(65536, vec![]);
        encode(input, &mut out, opt).unwrap();
        assert!(!out.get_ref().is_empty(), "no output flushed during pause");
        let frame = out.into_inner().unwrap();
        let mut restored = vec![];
        decode(frame.as_slice(), &mut restored, opt, &mut Meter::default()).unwrap();
        assert!(restored == bytes);
    }
}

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

#[test]
fn stored_packets_seed_later_matches() {
    // Incompressible bytes must still be available to a subsequent packet.
    let mut seed = 1234567u32;
    let mut data = Vec::new();
    for _ in 0..(3 * 65536) {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        data.push(seed as u8);
    }
    data.extend_from_within(..65536);
    let opt = Options {
        threads: 1,
        format: Format::Raw,
        ..Options::default()
    };
    let mut frame = Vec::new();
    encode(data.as_slice(), &mut frame, opt).unwrap();
    assert_eq!(&frame[..3], &[1, 255, 255]);
    assert!(frame.len() < 3 * 65536 + 1024);
    let mut restored = Vec::new();
    decode(frame.as_slice(), &mut restored, opt, &mut Meter::default()).unwrap();
    assert!(restored == data);
}
