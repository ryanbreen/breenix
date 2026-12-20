//! Hand-built blocks for each rule of docs/lzop-format.md. reference.py has
//! the same cases run by the reference.
use bu_lzo::{compress, decompress, Error, Work, WINDOW};

const END: [u8; 3] = [0x11, 0, 0];

fn decode(parts: &[&[u8]], size: usize) -> Option<Vec<u8>> {
    let mut plain = vec![0; size];
    let result = decompress(&parts.concat(), &mut plain, &mut Work::default());
    result.is_ok().then_some(plain)
}

/// Bytes without a repeat inside any window of this test.
fn noise(n: usize) -> Vec<u8> {
    let mut x = 1_u32;
    let next = || {
        x = x.wrapping_mul(0x915f_77f5).wrapping_add(0x3c6e_f35f);
        (x >> 24) as u8
    };
    std::iter::repeat_with(next).take(n).collect()
}

/// The extended form of a literal run in state 0.
fn run(data: &[u8]) -> Vec<u8> {
    let mut left = data.len() - 18;
    let mut out = vec![0];
    while left > 255 {
        out.push(0);
        left -= 255;
    }
    out.push(left as u8);
    out.extend(data);
    out
}

/// `packed` after `history`, which leaves state 0 through a copy of 3 bytes.
fn after(history: usize, packed: &[u8], added: usize) -> (Vec<u8>, Option<Vec<u8>>) {
    let mut plain = noise(history);
    let start = run(&plain);
    plain.extend_from_within(history - 1..);
    plain.extend([plain[history - 1]; 2]);
    let size = plain.len() + added;
    (plain, decode(&[&start, &[0x40, 0], packed, &END], size))
}

#[track_caller]
fn copies(history: usize, packed: &[u8], distance: usize, n: usize, trailing: &[u8]) {
    let (mut plain, got) = after(history, packed, n + trailing.len());
    for _ in 0..n {
        plain.push(plain[plain.len() - distance]);
    }
    plain.extend(trailing);
    assert!(got.is_some_and(|got| got == plain), "{packed:x?}");
}

#[test]
fn first_byte_is_a_run_from_18_up() {
    assert_eq!(decode(&[&[18], b"a", &END], 1).unwrap(), b"a");
    let long = noise(238);
    assert_eq!(decode(&[&[255], &long, &END], 238).unwrap(), long);
    // Its literals set the state: 2-byte copies after one, 3-byte after four.
    assert_eq!(decode(&[&[18], b"a", &[0, 0], &END], 3).unwrap(), b"aaa");
    assert!(decode(&[&[21], b"abcd", &[0, 0], &END], 7).is_none());
    // Below 18 it is an ordinary instruction.
    assert_eq!(decode(&[&[1], b"abcd", &END], 4).unwrap(), b"abcd");
}

#[test]
fn each_copy_has_its_lengths_and_distances() {
    copies(3000, &[0x40, 0], 1, 3, b"");
    copies(3000, &[0xff, 0xff, b'x', b'y', b'z'], 2048, 8, b"xyz");
    copies(20000, &[0x21, 0, 0], 1, 3, b"");
    copies(20000, &[0x3f, 0xfd, 0xff, b'x'], 16384, 33, b"x");
    copies(20000, &[0x20, 1, 0, 0], 1, 34, b"");
    copies(20000, &[0x20, 0, 0, 7, 4, 0], 2, 33 + 2 * 255 + 7, b"");
    copies(60000, &[0x11, 4, 0], 16385, 3, b"");
    copies(60000, &[0x17, 0xfe, 0xff, b'x', b'y'], 32767, 9, b"xy");
    copies(60000, &[0x18, 1, 0, 0], 32768, 10, b"");
    copies(60000, &[0x1f, 0xfc, 0xff], WINDOW, 9, b"");
}

#[test]
fn low_instructions_depend_on_the_state() {
    // State 0: a run, in both forms.
    let (plain, got) = after(3000, b"\x0f0123456789abcdefgh", 18);
    assert_eq!(got.unwrap()[plain.len()..], *b"0123456789abcdefgh");
    // State 4: a copy of 3 beyond 2,048 bytes.
    let (mut plain, got) = after(5000, b"\x01abcd\x0d\xffx", 4 + 3 + 1);
    plain.extend(b"abcd");
    let from = plain.len() - (2049 + 3 + 1020);
    plain.extend_from_within(from..from + 3);
    plain.extend(b"x");
    assert_eq!(got.unwrap(), plain);
    // States 1 to 3: a copy of 2.
    for trailing in 1..=3_u8 {
        let literals = &b"xyz"[..trailing.into()];
        let packed = [&[0x40 | trailing, 0], literals, &[0x0c, 0xff]].concat();
        let (mut plain, got) = after(3000, &packed, 3 + literals.len() + 2);
        plain.extend([plain[plain.len() - 1]; 3]);
        plain.extend(literals);
        let from = plain.len() - 1024;
        plain.extend_from_within(from..from + 2);
        assert_eq!(got.unwrap(), plain, "state {trailing}");
    }
}

#[test]
fn end_takes_any_length_and_low_bits() {
    let body = b"\x15abcd";
    for end in [
        &[0x11, 0, 0][..],
        &[0x17, 3, 0],
        &[0x10, 1, 2, 0],
        &[0x10, 0, 0, 9, 0, 0],
    ] {
        assert_eq!(decode(&[body, end], 4).unwrap(), b"abcd", "{end:x?}");
        assert!(decode(&[body, end], 5).is_none(), "output too short");
        assert!(decode(&[body, end], 3).is_none(), "output too long");
        assert!(decode(&[body, end, &[0]], 4).is_none(), "bytes after it");
    }
    // Bit 3 makes this a copy from 32,768 bytes back.
    assert!(decode(&[body, &[0x19, 0, 0]], 4).is_none());
}

#[test]
fn distance_stays_in_the_block() {
    assert_eq!(decode(&[b"\x15abcd\x4c\0", &END], 7).unwrap(), b"abcdabc");
    assert!(decode(&[b"\x15abcd\x50\0", &END], 7).is_none());
    assert!(decode(&[b"\x40\0", &END], 3).is_none());
}

#[test]
fn every_cut_fails() {
    let plain = [noise(300), b"abcabcabcabc".repeat(50), noise(90)].concat();
    let packed = compress(&plain, 9).unwrap();
    let mut out = vec![0; plain.len()];
    for end in 0..packed.len() {
        let cut = decompress(&packed[..end], &mut out, &mut Work::default());
        assert!(matches!(cut, Err(Error::Data)), "cut at {end}");
    }
}

#[test]
fn work_is_bounded() {
    let plain = vec![7; 100_000];
    let packed = compress(&plain, 1).unwrap();
    let mut out = vec![0; plain.len()];
    let mut work = Work::default();
    decompress(&packed, &mut out, &mut work).unwrap();
    let steps = work.steps;
    assert!(steps <= packed.len() as u64 + 1);
    let mut work = Work::limited(steps - 1);
    let limited = decompress(&packed, &mut out, &mut work);
    assert!(matches!(limited, Err(Error::Limit)));
}

/// Repeats at the edges of each instruction, joined by noise.
#[test]
fn encoder_and_decoder_agree_at_every_edge() {
    let source = noise(70_000);
    for level in [1, 5, 7, 9] {
        for distance in [
            1,
            2,
            8,
            9,
            1024,
            2048,
            2049,
            3072,
            3073,
            16384,
            16385,
            32768,
            WINDOW,
            WINDOW + 1,
        ] {
            for n in [2, 3, 4, 8, 9, 10, 33, 34, 264, 265, 288, 289] {
                for trailing in [0, 1, 3, 4, 18, 19] {
                    let mut plain = source[..distance.max(40)].to_vec();
                    for _ in 0..n {
                        plain.push(plain[plain.len() - distance]);
                    }
                    plain.extend(&source[60_000..60_000 + trailing]);
                    plain.extend([0; 600]);
                    let packed = compress(&plain, level).expect("the zeros shrink");
                    assert!(decode(&[&packed], plain.len()).is_some_and(|got| got == plain));
                }
            }
        }
    }
}
