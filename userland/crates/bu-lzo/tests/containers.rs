//! Hand-built members for rules C1 to C9 of docs/lzop-format.md.
use bu_crc::{adler32, crc32};
use bu_lzo::*;
use std::io;

const GOOD: [u8; 9] = [0x12, b'a', 0x20, 0xa6, 0, 0, 0x11, 0, 0];
const PLAIN: [u8; 200] = [b'a'; 200];

fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_be_bytes()).collect()
}

struct Member {
    writer: u16,
    needed: u16,
    method: u8,
    level: u8,
    flags: u32,
    extra: Vec<u8>,
    sums: Vec<u32>,
    data: Vec<u8>,
}

impl Default for Member {
    fn default() -> Self {
        Self {
            writer: 0x1040,
            needed: 0x0940,
            method: 1,
            level: 5,
            flags: UNIX,
            extra: Vec::new(),
            sums: Vec::new(),
            data: GOOD.to_vec(),
        }
    }
}

impl Member {
    fn bytes(&self) -> Vec<u8> {
        let long = self.writer >= 0x0940;
        let mut h = [self.writer.to_be_bytes(), [0x20, 0xa0]].concat();
        if long {
            h.extend(self.needed.to_be_bytes());
        }
        h.push(self.method);
        if long {
            h.push(self.level);
        }
        h.extend(words(&[self.flags]));
        if self.flags & 1 << 11 != 0 {
            h.extend(words(&[1]));
        }
        h.extend(words(&[0o100_640, 7]));
        if long {
            h.extend(words(&[1]));
        }
        h.extend(b"\x03a\xffb");
        let sum = if self.flags & HEADER_CRC != 0 {
            crc32(0, &h)
        } else {
            adler32(1, &h)
        };
        let sizes = [200, self.data.len() as u32];
        [
            MAGIC.to_vec(),
            h,
            words(&[sum]),
            self.extra.clone(),
            words(&sizes),
            words(&self.sums),
            self.data.clone(),
            words(&[0]),
        ]
        .concat()
    }
}

fn read(bytes: &[u8], sums: Sums) -> Result<(Header, Vec<u8>), Error> {
    let mut reader = Reader::new(bytes, sums);
    let header = reader.first()?;
    let mut plain = Vec::new();
    let mut work = Work::default();
    while let Some(block) = reader.block(&mut work)? {
        plain.extend(block);
    }
    assert!(matches!(reader.after()?, After::End));
    Ok((header, plain))
}

#[track_caller]
fn good(member: &Member) -> Header {
    let (header, plain) = read(&member.bytes(), Sums::Check).unwrap();
    assert_eq!(plain, PLAIN);
    header
}

#[track_caller]
fn refused(member: &Member, reason: &str) {
    let error = read(&member.bytes(), Sums::Check).unwrap_err();
    assert_eq!(error.to_string(), reason);
}

#[test]
fn both_header_layouts() {
    let header = good(&Member::default());
    assert_eq!(header.name, b"a\xffb");
    assert_eq!((header.mode, header.mtime), (0o100_640, 1 << 32 | 7));
    let old = good(&Member {
        writer: 0x093f,
        ..Member::default()
    });
    assert_eq!((old.level, old.mtime), (0, 7));
}

#[test]
fn unknown_fields_are_refused() {
    let m = Member::default;
    refused(
        &Member {
            writer: 0x08ff,
            ..m()
        },
        "header corrupted",
    );
    refused(
        &Member {
            needed: 0x08ff,
            ..m()
        },
        "header corrupted",
    );
    refused(
        &Member {
            needed: 0x1041,
            ..m()
        },
        "you need a newer version of lzop",
    );
    good(&Member {
        needed: 0x0900,
        ..m()
    });
    for method in [0, 4] {
        refused(&Member { method, ..m() }, "unknown compression method");
    }
    refused(&Member { level: 10, ..m() }, "unknown compression level");
    for bit in 14..20 {
        refused(
            &Member {
                flags: 1 << bit,
                ..m()
            },
            "unknown header flags",
        );
    }
    for bit in [4, 5, 7, 20, 31] {
        good(&Member {
            flags: 1 << bit,
            ..m()
        });
    }
    for flags in [ADLER_PACKED, CRC_PACKED] {
        refused(&Member { flags, ..m() }, "header corrupted");
    }
}

#[test]
fn header_sum_and_extra_field() {
    good(&Member {
        flags: HEADER_CRC,
        ..Member::default()
    });
    let mut bytes = Member::default().bytes();
    bytes[20] ^= 1;
    let error = read(&bytes, Sums::Skip).unwrap_err();
    assert_eq!(error.to_string(), "header corrupted (checksum error)");
    let field = [words(&[9000]), vec![3; 9000]].concat();
    for (flags, sum, ok) in [
        (1 << 6, adler32(1, &field), true),
        (1 << 6, crc32(0, &field), false),
        (1 << 6 | HEADER_CRC, crc32(0, &field), true),
    ] {
        let member = Member {
            flags,
            extra: [field.clone(), words(&[sum])].concat(),
            ..Member::default()
        };
        assert_eq!(read(&member.bytes(), Sums::Check).is_ok(), ok);
    }
}

#[test]
fn sums_have_one_order_and_are_checked() {
    let flags = ADLER_PLAIN | CRC_PLAIN | ADLER_PACKED | CRC_PACKED;
    let sums = vec![
        adler32(1, &PLAIN),
        crc32(0, &PLAIN),
        adler32(1, &GOOD),
        crc32(0, &GOOD),
    ];
    for wrong in 0..4 {
        let mut member = Member {
            flags,
            sums: sums.clone(),
            ..Member::default()
        };
        good(&member);
        member.sums[wrong] ^= 1;
        let reason = ["Checksum error", "Checksum error (lzop file corrupted)"][wrong / 2];
        refused(&member, reason);
        assert_eq!(read(&member.bytes(), Sums::Skip).unwrap().1, PLAIN);
    }
    // A stored block has no sums of packed bytes.
    good(&Member {
        flags,
        sums: sums[..2].to_vec(),
        data: PLAIN.to_vec(),
        ..Member::default()
    });
}

#[test]
fn block_sizes() {
    let start = Member::default().bytes();
    let start = &start[..start.len() - 4 - GOOD.len() - 8];
    let block = |sizes: &[u32]| read(&[start, &words(sizes)].concat(), Sums::Check).unwrap_err();
    assert!(matches!(block(&[20, 0]), Error::Block));
    assert!(matches!(block(&[20, 21]), Error::Block));
    assert!(matches!(block(&[BLOCK as u32 + 1, 9]), Error::Large));
    assert!(matches!(block(&[BLOCK as u32, 9]), Error::Truncated));
    assert!(matches!(block(&[]), Error::Truncated));
}

#[test]
fn endings() {
    let one = Member::default().bytes();
    for (tail, want) in [
        (&b""[..], "end"),
        (&[0; 9000], "end"),
        (b"junk", "garbage"),
        (b"\x89LZOP\r\n\x1a\n", "garbage"),
        (&MAGIC[..1], "cut"),
        (&MAGIC[..8], "cut"),
        (&[&[0; 9000][..], b"x"].concat(), "garbage"),
        (&[&[0; 9], &one[..]].concat(), "garbage"),
        (&one, "member"),
    ] {
        let bytes = [&one, tail].concat();
        let mut reader = Reader::new(&bytes[..], Sums::Check);
        reader.first().unwrap();
        while reader.skip().unwrap().is_some() {}
        let got = match reader.after().unwrap() {
            After::End => "end",
            After::Garbage { cut: false } => "garbage",
            After::Garbage { cut: true } => "cut",
            After::Member(_) => "member",
        };
        assert_eq!(got, want);
    }
}

#[test]
fn every_cut_of_a_member_fails() {
    let bytes = Member::default().bytes();
    for end in 0..bytes.len() {
        let want = if end < MAGIC.len() {
            "not a lzop file"
        } else {
            "unexpected end of file"
        };
        let error = read(&bytes[..end], Sums::Check).unwrap_err();
        assert_eq!(error.to_string(), want, "cut at {end}");
    }
}

#[test]
fn encoder_output_reads_back() {
    let mut data = b"0123456789".repeat(30_000);
    data.extend((0..5000_u32).map(|n| (n.wrapping_mul(0x9e37_79b1) >> 24) as u8));
    let every = ADLER_PLAIN | CRC_PLAIN | ADLER_PACKED | CRC_PACKED;
    for (flags, filter) in [
        (0, 0),
        (every, 0),
        (every | HEADER_CRC, 1),
        (CRC_PLAIN | PATH, 16),
    ] {
        for data in [&data[..], b"", b"x"] {
            let header = Header {
                method: 3,
                level: 9,
                flags: UNIX | flags,
                filter,
                mode: 0o100_644,
                mtime: 1 << 33,
                name: b"dir/\xff".to_vec(),
            };
            let mut out = Vec::new();
            encode(data, &mut out, &header).unwrap();
            let (read_back, plain) = read(&out, Sums::Check).unwrap();
            assert!(plain == data);
            // The reference refuses a stored block with a filter and sums of
            // packed bytes, so a filter turns those sums off.
            let expected = if filter == 0 {
                header.flags
            } else {
                (header.flags | 1 << 11) & !(ADLER_PACKED | CRC_PACKED)
            };
            assert_eq!(read_back.flags, expected);
            assert_eq!(
                (read_back.name, read_back.mtime),
                (header.name, header.mtime)
            );
        }
    }
}

#[test]
fn read_errors_keep_their_kind() {
    struct Broken;
    impl io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
    let error = Reader::new(Broken, Sums::Check).first().unwrap_err();
    assert!(matches!(error, Error::Io(e) if e.kind() == io::ErrorKind::PermissionDenied));
}
