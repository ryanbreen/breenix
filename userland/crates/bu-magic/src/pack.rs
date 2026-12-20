//! Compressed streams and archives.
use crate::{date, le16, le32, Input, Match};

/// RFC 1952 section 2.3. The size in section 2.3.1 is that of the last member.
pub fn gzip(input: &Input) -> Option<Match> {
    let &[0x1f, 0x8b, method, flags, m0, m1, m2, m3, extra, system, ref rest @ ..] = input.head
    else {
        return None;
    };
    let mut text = b"gzip compressed data".to_vec();
    let mut note = |words: &str| text.extend([", ", words].concat().into_bytes());
    if method != 8 {
        note(if method < 8 {
            "reserved method"
        } else {
            "unknown method"
        });
    }
    for (bit, words) in [(1, "ASCII"), (2, "has CRC"), (4, "extra field")] {
        if flags & bit != 0 {
            note(words);
        }
    }
    let skip = match flags & 4 {
        0 => Some(0),
        _ => le16(rest, 0).map(|n| 2 + usize::from(n)),
    };
    let name = skip
        .and_then(|n| rest.get(n..))
        .filter(|_| flags & 8 != 0)
        .and_then(|name| Some(&name[..name.iter().position(|&b| b == 0)?]));
    if let Some(name) = name {
        text.extend(b", was \"");
        text.extend(name);
        text.push(b'"');
    }
    let mut note = |words: &str| text.extend([", ", words].concat().into_bytes());
    if flags & 16 != 0 {
        note("has comment");
    }
    let time = u32::from_le_bytes([m0, m1, m2, m3]);
    if time != 0 {
        note(&format!("last modified: {}", date(time)));
    }
    match extra {
        2 => note("max compression"),
        4 => note("max speed"),
        _ => {}
    }
    const SYSTEMS: [&str; 14] = [
        "FAT filesystem (MS-DOS, OS/2, NT)",
        "Amiga",
        "VMS",
        "Unix",
        "VM/CMS",
        "Atari",
        "HPFS filesystem (OS/2, NT)",
        "MacOS",
        "Z-System",
        "CP/M",
        "TOPS/20",
        "NTFS filesystem (NT)",
        "QDOS",
        "Acorn RISCOS",
    ];
    if let Some(system) = SYSTEMS.get(usize::from(system)) {
        note(&format!("from {system}"));
    }
    // The shortest member has a 10-byte header, 2 bytes of data, and 8 after.
    if let Some(size) = input.size.filter(|&n| n >= 20) {
        if let Some(size) = input.slice(size - 4, 4).and_then(|b| le32(&b, 0)) {
            note(&format!("original size modulo 2^32 {size}"));
        }
    }
    Some(Match::new(text, "application/gzip").extensions("gz/tgz"))
}

/// Joe Tsai, BZIP2: Format Specification (2016-03-17), section 2.2.1: `BZh` and
/// a level from 1 to 9, in units of 100 kB.
pub fn bzip2(head: &[u8]) -> Option<Match> {
    let [b'B', b'Z', b'h', level @ b'1'..=b'9', ..] = head else {
        return None;
    };
    let text = format!("bzip2 compressed data, block size = {}00k", level - b'0');
    Some(Match::new(text, "application/x-bzip2").extensions("bz2"))
}

/// The .xz File Format 1.2.1, sections 2.1.1.1 and 2.1.1.2.
pub fn xz(head: &[u8]) -> Option<Match> {
    let flags = head.strip_prefix(b"\xfd7zXZ\0")?;
    let check = match flags.get(1) {
        Some(0) => ", checksum NONE",
        Some(1) => ", checksum CRC32",
        Some(4) => ", checksum CRC64",
        Some(10) => ", checksum SHA-256",
        _ => "",
    };
    let text = format!("XZ compressed data{check}");
    Some(Match::new(text, "application/x-xz").extensions("xz"))
}

/// RFC 8878. A skippable frame (3.1.2) can come before the first real one.
pub fn zstd(head: &[u8]) -> Option<Match> {
    const MIME: &str = "application/zstd";
    let mut rest = head;
    while matches!(le32(rest, 0)?, 0x184d_2a50..=0x184d_2a5f) {
        rest = rest
            .get(8..)?
            .get(usize::try_from(le32(rest, 4)?).ok()?..)?;
    }
    // Section 5, the dictionary format.
    if let Some(id) = rest.strip_prefix(b"\x37\xa4\x30\xec") {
        let text = format!("Zstandard dictionary (ID {})", le32(id, 0)?);
        return Some(Match::new(text, "application/x-std-dictionary"));
    }
    let frame = rest.strip_prefix(b"\x28\xb5\x2f\xfd")?;
    // Section 3.1.1.1. The descriptor gives the size of the dictionary ID, and
    // a window descriptor sits between them unless the frame is one segment.
    let &descriptor = frame.first()?;
    let start = if descriptor & 0x20 == 0 { 2 } else { 1 };
    let id = match descriptor & 3 {
        0 => "None".to_owned(),
        1 => frame.get(start)?.to_string(),
        2 => le16(frame, start)?.to_string(),
        _ => le32(frame, start)?.to_string(),
    };
    let text = format!("Zstandard compressed data (v0.8+), Dictionary ID: {id}");
    Some(Match::new(text, MIME).extensions("zst"))
}

/// POSIX pax(1), "ustar Interchange Format". The checksum adds up the header's
/// bytes, with its own field taken as spaces.
pub fn tar(head: &[u8]) -> Option<Match> {
    const SUM: std::ops::Range<usize> = 148..156;
    let header: &[u8; 512] = head.first_chunk()?;
    let digits = header[SUM].trim_ascii_start();
    let digits = &digits[..digits
        .iter()
        .take_while(|b| matches!(b, b'0'..=b'7'))
        .count()];
    let stored = u32::from_str_radix(std::str::from_utf8(digits).ok()?, 8).ok()?;
    let sum = (0..512).map(|i| {
        if SUM.contains(&i) {
            32
        } else {
            u32::from(header[i])
        }
    });
    if sum.sum::<u32>() != stored {
        return None;
    }
    // GNU tar's manual, "Basic Tar Format", gives the older magic its spaces.
    let (text, extensions) = match &header[257..265] {
        b"ustar  \0" => ("POSIX tar archive (GNU)", "tar/gtar"),
        [b'u', b's', b't', b'a', b'r', 0, ..] => ("POSIX tar archive", "tar/ustar"),
        _ => ("tar archive", "tar"),
    };
    Some(Match::new(text, "application/x-tar").extensions(extensions))
}

/// The magic in the same header, without the checksum. The MIME types tell that
/// this rule answered. A V7 header has no magic, so there the checksum decides.
pub fn tar_magic(head: &[u8]) -> Option<Match> {
    let (text, mime, extensions) = match head.get(257..265)? {
        b"ustar  \0" => ("POSIX tar archive (GNU)", "application/x-gtar", "tar/gtar"),
        [b'u', b's', b't', b'a', b'r', 0, ..] => {
            ("POSIX tar archive", "application/x-ustar", "tar/ustar")
        }
        _ => return tar(head),
    };
    Some(Match::new(text, mime).extensions(extensions))
}

/// cpio(5), and POSIX pax(1), "cpio Interchange Format", for the octal one.
pub fn cpio(head: &[u8]) -> Option<Match> {
    const MIME: &str = "application/x-cpio";
    let ascii = |digits: usize, radix| {
        let fields = head.get(6..digits)?;
        fields
            .iter()
            .all(|&b| char::from(b).is_digit(radix))
            .then_some(())
    };
    let kind = match head.get(..6)? {
        b"070701" => ascii(110, 16).map(|_| "SVR4 with no CRC"),
        b"070702" => ascii(110, 16).map(|_| "SVR4 with CRC"),
        b"070707" => ascii(76, 8).map(|_| "pre-SVR4 or odc"),
        _ => None,
    };
    if let Some(kind) = kind {
        let text = format!("ASCII cpio archive ({kind})");
        return Some(Match::new(text, MIME).extensions("cpio"));
    }
    // The old header is 13 words of 16 bits in either order. Its 32-bit
    // fields store the high half first in both.
    let (order, swapped): (fn([u8; 2]) -> u16, _) = match head {
        [0xc7, 0x71, ..] => (u16::from_le_bytes, ""),
        [0x71, 0xc7, ..] => (u16::from_be_bytes, "byte-swapped "),
        _ => return None,
    };
    let word = |i: usize| crate::field(head, 2 * i).map(order);
    let long = |i: usize| Some(u32::from(word(i)?) << 16 | u32::from(word(i + 1)?));
    let name = head.get(26..)?.get(..usize::from(word(10)?))?;
    let (&0, name) = name.split_last()? else {
        return None;
    };
    let mut text = format!(
        "{swapped}cpio archive; device {}, inode {}, mode {:o}, uid {}, gid {}, modified {}, {} bytes \"",
        word(1)?,
        word(2)?,
        word(3)?,
        word(4)?,
        word(5)?,
        date(long(8)?),
        long(11)?,
    )
    .into_bytes();
    text.extend(name);
    text.push(b'"');
    Some(Match::new(text, MIME).extensions("cpio"))
}

/// PKWARE APPNOTE 6.3.10, section 4.4.5.
fn method(id: u16) -> String {
    let name = match id {
        0 => "store",
        1 => "Shrinking",
        6 => "Imploding",
        8 => "deflate",
        9 => "deflate64",
        10 => "Library imploding",
        12 => "bzip2",
        14 => "lzma",
        16 => "CMPSC (IBM z/OS)",
        18 => "IBM TERSE",
        19 => "IBM LZ77 (z/Architecture)",
        20 => "Zstd (deprecated)",
        93 => "Zstd",
        94 => "MP3",
        95 => "xz",
        96 => "Jpeg",
        97 => "WavPack",
        98 => "PPMd",
        99 => "AES Encrypted",
        _ => return format!("[{id:#x}]"),
    };
    name.to_owned()
}

/// APPNOTE sections 4.3.7 (local header), 4.3.12 (central directory), and
/// 4.3.16 (end record). The directory describes the first member in full.
pub fn zip(input: &Input) -> Option<Match> {
    const MIME: &str = "application/zip";
    let describe = |text: String| Match::new(text, MIME).extensions("zip");
    let version = |n: u16| format!("v{}.{}", (n & 0xff) / 10, (n & 0xff) % 10);
    if input.head.starts_with(b"PK\x05\x06") {
        return Some(describe("Zip archive data (empty)".into()));
    }
    let end = input
        .size
        .and_then(|size| input.slice(size.checked_sub(22)?, 22))
        .filter(|end| end.starts_with(b"PK\x05\x06"));
    let entry = end
        .and_then(|end| input.slice(le32(&end, 16)?.into(), 46))
        .filter(|entry| entry.starts_with(b"PK\x01\x02"));
    if let Some(entry) = entry {
        let word = |offset| le16(&entry, offset);
        // Section 4.4.2.2. The reference name for the first system is blank.
        const SYSTEMS: [&str; 20] = [
            "",
            " Amiga",
            " OpenVMS",
            " UNIX",
            " VM/CMS",
            " Atari ST",
            " OS/2",
            " Macintosh",
            " Z-System",
            " CP/M",
            " Windows NTFS",
            " MVS",
            " VSE",
            " Acorn Risc",
            " VFAT",
            " alternate MVS",
            " BeOS",
            " Tandem",
            " OS/400",
            " OS X",
        ];
        let system = SYSTEMS.get(usize::from(word(4)? >> 8)).unwrap_or(&"");
        // Section 4.4.6 uses the date and time words of MS-DOS.
        let (time, day) = (word(12)?, word(14)?);
        const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
        let month = usize::from(day >> 5 & 15).wrapping_sub(1).saturating_mul(3);
        let month = MONTHS.get(month..month.saturating_add(3)).unwrap_or("?");
        return Some(describe(format!(
            "Zip archive data, made by {}{system}, extract using at least {}, last modified \
             {month} {:02} {} {:02}:{:02}:{:02}, uncompressed size {}, method={}",
            version(word(4)?),
            version(word(6)?),
            day & 31,
            1980 + (day >> 9),
            time >> 11,
            time >> 5 & 63,
            2 * (time & 31),
            le32(&entry, 24)?,
            method(word(10)?),
        )));
    }
    let header = input.head.get(..30)?.strip_prefix(b"PK\x03\x04")?;
    Some(describe(format!(
        "Zip archive data, at least {} to extract, compression method={}",
        version(le16(header, 0)?),
        method(le16(header, 4)?),
    )))
}

#[test]
fn tar_checksum_decides() {
    let mut header = [0; 512];
    header[..6].copy_from_slice(b"member");
    header[257..263].copy_from_slice(b"ustar\0");
    header[148..156].fill(b' ');
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    assert_eq!(tar(&header).unwrap().description, b"POSIX tar archive");
    header[0] = b'n';
    assert_eq!(tar(&header), None);
}
