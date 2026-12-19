use bu_flate::{decode, encode, Format, Work};
use std::io::{BufReader, Cursor};

#[test]
fn truncated_member_emits_only_completed_windows() {
    let stream = include_bytes!("../../../gunzip/suite/inputs/dynamic.in");
    let plain = include_bytes!("../../../gunzip/suite/golden/dynamic.out");
    // Remove the gzip trailer and the last byte of the final block.
    let mut input = &stream[..stream.len() - 9];
    let mut out = Vec::new();
    let error = decode(&mut input, &mut out, Format::Gzip, &mut Work::default()).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    assert_eq!(out, &plain[..65536]);
}

#[test]
fn buffered_tokens_stop_at_the_same_work_limit_as_single_bytes() {
    let stream = include_bytes!("../../../gunzip/suite/inputs/dynamic.in");
    let plain = include_bytes!("../../../gunzip/suite/golden/dynamic.out");
    let run = |capacity, limit| {
        let mut input = BufReader::with_capacity(capacity, stream.as_slice());
        let mut out = Vec::new();
        let mut work = Work::limited(limit);
        let result = decode(&mut input, &mut out, Format::Gzip, &mut work);
        (work.steps, out, result.err().map(|e| e.to_string()))
    };
    let (steps, output, error) = run(1, u64::MAX);
    assert_eq!(error, None);
    assert_eq!(output, plain.as_slice());
    for limit in [32768, 65536, steps - 1, steps] {
        let expected = run(1, limit);
        assert_eq!(expected.2.is_none(), limit == steps);
        for capacity in [8, 23, stream.len()] {
            assert_eq!(run(capacity, limit), expected);
        }
    }
}

#[test]
fn matches_cross_windows_and_short_input_buffers() {
    // Exercise overlapping copies and short matches across a history flush.
    let mut plain = Vec::new();
    for n in 1..=32 {
        plain.extend((0..4097).map(|i| (i % n + 128) as u8));
    }
    let mut stream = Vec::new();
    encode(&mut &plain[..], &mut stream, Format::Raw, 1, None, 0).unwrap();
    stream.extend_from_slice(b"next record");
    let mut expected_steps = None;
    for capacity in [1, 7, 8, 9, 17, 65536] {
        let mut input = BufReader::with_capacity(capacity, stream.as_slice());
        let mut work = Work::default();
        let mut out = Vec::new();
        decode(&mut input, &mut out, Format::Raw, &mut work).unwrap();
        assert_eq!(out, plain);
        assert_eq!(*expected_steps.get_or_insert(work.steps), work.steps);
        out.clear();
        std::io::Read::read_to_end(&mut input, &mut out).unwrap();
        assert_eq!(out, b"next record");
    }
}

// RFC 1951 §3.2.2. Append one canonical code, first bit lowest.
fn code(bits: &mut Vec<bool>, lengths: &[u8], symbol: usize) {
    let length = lengths[symbol];
    let mut value = lengths[..symbol].iter().filter(|&&n| n == length).count();
    for n in 1..length {
        value += lengths.iter().filter(|&&x| x == n).count() << (length - n);
    }
    bits.extend((0..length).rev().map(|i| value >> i & 1 != 0));
}

#[test]
fn dynamic_distance_count_matches_gzip() {
    // A and end-of-block each have a one-bit code. Symbol 18 repeats
    // length 0 for the unused distances. Vary its repeat count with
    // HDIST so that even the rejected members are complete.
    let member = |count: u8| {
        let hdist = 0xc0 | (count - 1);
        let repeat = count - 11;
        let data = [
            31, 139, 8, 0, 0, 0, 0, 0, 0, 255, // gzip header
            5, hdist, 1, 5, 0, 0, 0, 0, 0xa0, 0x6d, 0xfd, 0x3f, 0xd5, repeat,
            1, // final block
            0x8b, 0x9e, 0xd9, 0xd3, 1, 0, 0, 0, // CRC and size
        ];
        let mut out = Vec::new();
        decode(&mut &data[..], &mut out, Format::Gzip, &mut Work::default()).map(|_| out)
    };
    assert_eq!(member(30).unwrap(), b"A");
    for count in [31, 32] {
        assert_eq!(
            member(count).unwrap_err().to_string(),
            "invalid compressed data--format violated"
        );
    }
}

#[test]
fn fifteen_bit_codes_in_both_alphabets() {
    // One code of each length from 1 to 14 and two of 15, so the literals,
    // match lengths, distances, and end code include long codes.
    let literals = [
        97, 285, 98, 257, 99, 265, 100, 284, 101, 102, 280, 103, 268, 104, 256, 105,
    ];
    let distances = [0, 4, 1, 9, 2, 13, 3, 20, 7, 15, 8, 23, 16, 22, 21, 24];
    let lengths = |symbols: [usize; 16], size| {
        let mut lengths = vec![0; size];
        for (i, symbol) in symbols.into_iter().enumerate() {
            lengths[symbol] = 15.min(i as u8 + 1);
        }
        lengths
    };
    let (literal, distance) = (lengths(literals, 286), lengths(distances, 30));
    let field =
        |bits: &mut Vec<bool>, value: usize, n| bits.extend((0..n).map(|i| value >> i & 1 != 0));

    // A final dynamic block. The sixteen code lengths get four-bit codes.
    let mut bits = Vec::new();
    for (value, n) in [(1, 1), (2, 2), (29, 5), (29, 5), (15, 4)] {
        field(&mut bits, value, n);
    }
    let widths = [4; 16];
    for symbol in [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ] {
        field(&mut bits, if symbol < 16 { 4 } else { 0 }, 3);
    }
    for &length in literal.iter().chain(&distance) {
        code(&mut bits, &widths, length.into());
    }

    let mut plain: Vec<u8> = Vec::new();
    for round in 0..3 {
        for &symbol in literals.iter().filter(|&&n| n < 256) {
            code(&mut bits, &literal, symbol);
            plain.push(symbol as u8);
        }
        // Base lengths and distances with their extra bits (§3.2.5).
        for (symbol, base, extra) in [
            (257, 3, 0),
            (265, 11, 1),
            (268, 17, 1),
            (280, 115, 4),
            (284, 227, 5),
            (285, 258, 0),
        ] {
            for d in distances {
                let more = [0, (1 << extra) - 1, 0][round];
                let wide = (d as u32 / 2).saturating_sub(1);
                let reach = if d < 2 {
                    d + 1
                } else {
                    ((2 + d % 2) << wide) + 1
                };
                let further = [0, (1 << wide) - 1, (1 << wide) / 2][round];
                if reach + further > plain.len() {
                    continue;
                }
                code(&mut bits, &literal, symbol);
                field(&mut bits, more, extra);
                code(&mut bits, &distance, d);
                field(&mut bits, further, wide);
                for _ in 0..base + more {
                    plain.push(plain[plain.len() - reach - further]);
                }
            }
        }
    }
    code(&mut bits, &literal, 256);
    let stream: Vec<u8> = bits
        .chunks(8)
        .map(|byte| byte.iter().rev().fold(0, |n, &bit| n << 1 | u8::from(bit)))
        .collect();

    // One byte at a time, and as a whole span.
    for capacity in [1, stream.len()] {
        let mut input = BufReader::with_capacity(capacity, stream.as_slice());
        let mut out = Vec::new();
        decode(&mut input, &mut out, Format::Raw, &mut Work::default()).unwrap();
        assert!(out == plain, "capacity {capacity}");
    }
}

#[test]
fn fixed_distances_at_the_window_limit() {
    // A full stored window followed by a fixed length-three match.
    // Code 29 with 13 extra bits set reaches the first byte. Codes
    // 30 and 31 are reserved even with a full history (RFC 1951 §3.2.6).
    let mut stream = vec![0, 0, 128, 255, 127];
    stream.extend_from_slice(b"abc");
    stream.resize(5 + 32768, 0);
    for code in [0xde, 0x3e, 0x7e] {
        let mut input = stream.clone();
        input.extend_from_slice(&[3, code, 255, 15, 0]);
        let mut out = Vec::new();
        let result = decode(&mut &input[..], &mut out, Format::Raw, &mut Work::default());
        if code == 0xde {
            result.unwrap();
            assert_eq!(&out[32768..], b"abc");
        } else {
            assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        }
    }
}

#[test]
fn raw_lookahead_preserves_stored_blocks_and_following_bytes() {
    // RFC 1951 §3.2. A fixed 'A', a stored block starting two bits into
    // the third byte, and a final fixed 'B' followed by unrelated bytes.
    let stream = [
        0x72, 0x04, 0x00, 3, 0, 0xfc, 0xff, 0, 0xff, 1, 0x73, 0x02, 0,
    ];
    let tail = b"next record";
    let data = [stream.as_slice(), tail].concat();
    for capacity in 1..=data.len() {
        let mut input = BufReader::with_capacity(capacity, data.as_slice());
        let mut output = Vec::new();
        let mut work = Work::limited(11);
        decode(&mut input, &mut output, Format::Raw, &mut work).unwrap();
        assert_eq!(output, b"A\0\xff\x01B");
        assert_eq!(work.steps, 11);
        let mut rest = Vec::new();
        std::io::Read::read_to_end(&mut input, &mut rest).unwrap();
        assert_eq!(rest, tail);
    }
}

#[test]
fn gzip_match_cannot_reach_into_the_previous_member() {
    // Flush a full batch so the retained window contains A's.
    let plain = vec![b'A'; 192 * 1024];
    let mut stream = Vec::new();
    encode(&mut &plain[..], &mut stream, Format::Gzip, 1, None, 0).unwrap();
    stream.extend_from_slice(&[
        31, 139, 8, 0, 0, 0, 0, 0, 0, 255, // gzip header
        3, 2, 0, // final fixed block, length three, distance one, and end
    ]);
    // A decoder that kept the window would even pass the trailer checks.
    stream.extend_from_slice(&bu_crc::crc32(0, b"AAA").to_le_bytes());
    stream.extend_from_slice(&3u32.to_le_bytes());
    // Pad with 32 NUL bytes so the whole-span read takes the fast path.
    stream.extend_from_slice(&[0; 32]);
    for capacity in [1, stream.len()] {
        let mut input = BufReader::with_capacity(capacity, stream.as_slice());
        let mut out = Vec::new();
        let error = decode(&mut input, &mut out, Format::Gzip, &mut Work::default()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid compressed data--format violated"
        );
        assert!(out == plain, "capacity {capacity}");
    }
}

#[test]
fn only_a_complete_magic_starts_another_gzip_member() {
    let member = include_bytes!("../../../zcat/suite/inputs/stdin.in");
    let decode_tail = |tail: &[u8]| {
        let data = [member.as_slice(), tail].concat();
        let mut input = BufReader::with_capacity(1, data.as_slice());
        let mut out = Vec::new();
        let stats = decode(&mut input, &mut out, Format::Gzip, &mut Work::default())?;
        Ok::<_, std::io::Error>((stats, out))
    };
    let plain = include_bytes!("../../../zcat/suite/golden/stdin.out");
    for tail in [b"\x1fXYZ".as_slice(), b"\x1f"] {
        let (stats, out) = decode_tail(tail).unwrap();
        assert!(stats.trailing);
        assert_eq!(out, plain);
    }
    let (stats, out) = decode_tail(member).unwrap();
    assert_eq!(stats.members, 2);
    assert_eq!(out, plain.repeat(2));
    assert_eq!(
        decode_tail(b"\x1f\x8b\x08").unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
}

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
