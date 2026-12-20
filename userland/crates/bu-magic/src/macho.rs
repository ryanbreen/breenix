//! Apple, OS X ABI Mach-O File Format Reference, and the loader documentation
//! for the processor and flag values added since.
use crate::{be32, le32, Input, Match};

const MIME: &str = "application/x-mach-binary";
const WIDE: u32 = 0x0100_0000;
const NARROW: u32 = 0x0200_0000;

/// cputype and cpusubtype. The top byte of the subtype holds capabilities.
fn processor(kind: u32, subtype: u32) -> String {
    let model = subtype & 0x00ff_ffff;
    let name = match (kind, model) {
        (7, 3) => "i386",
        (7, 4) => "i486",
        (0x0100_0007, 3) => "x86_64",
        (0x0100_0007, 8) => "x86_64h",
        (12, 0) => "arm",
        (12, 6) => "armv6",
        (12, 9) => "armv7",
        (12, 11) => "armv7s",
        (0x0100_000c, 0) => "arm64",
        (0x0100_000c, 1) => "arm64v8",
        (0x0100_000c, 2) => "arm64e",
        (0x0200_000c, 1) => "armv8",
        (18, 0) => "ppc",
        (0x0100_0012, 0) => "ppc64",
        _ => {
            let family = match kind {
                7 => "i386",
                0x0100_0007 => "x86_64",
                12 => "arm",
                0x0100_000c => "arm64",
                18 => "ppc",
                0x0100_0012 => "ppc64",
                _ => return format!("architecture={}", kind & !(WIDE | NARROW)),
            };
            return format!("{family} subarchitecture={model}");
        }
    };
    name.to_owned()
}

type Word = fn(&[u8], usize) -> Option<u32>;

fn header(head: &[u8]) -> Option<Match> {
    let (read, little): (Word, bool) = match head.get(..4)? {
        b"\xce\xfa\xed\xfe" | b"\xcf\xfa\xed\xfe" => (le32, true),
        b"\xfe\xed\xfa\xce" | b"\xfe\xed\xfa\xcf" => (be32, false),
        _ => return None,
    };
    let word = |i: usize| read(head, 4 * i);
    let (cpu, subtype, kind) = (word(1)?, word(2)?, word(3)?);
    // sizeofcmds has to be there too, so a short file is not described.
    let flags = word(5).and(word(6))?;
    let mut text = String::from("Mach-O ");
    if little {
        text.push_str(match cpu & (WIDE | NARROW) {
            WIDE => "64-bit ",
            NARROW => "64_32-bit ",
            _ => "",
        });
    }
    text.push_str(&processor(cpu, subtype));
    // The pointer authentication ABI marks its version in the capabilities.
    if cpu == 0x0100_000c && subtype & 0x8000_00ff == 0x8000_0002 {
        text.push_str(&format!(" (caps: PAC{:02})", subtype >> 24 & 15));
    }
    let extensions = match kind {
        1 => "o",
        6 => "dylib",
        8 => "bundle/dylib",
        _ => "",
    };
    text.push_str(match kind {
        1 => " object",
        2 => " executable",
        3 => " fixed virtual memory shared library",
        4 => " core",
        5 => " preload executable",
        6 => " dynamically linked shared library",
        7 => " dynamic linker",
        8 => " bundle",
        9 => " dynamically linked shared library stub",
        10 => " dSYM companion file",
        11 => " kext bundle",
        0 => "",
        _ => " filetype=",
    });
    if kind > 11 {
        text.push_str(&kind.to_string());
    }
    // The flags from MH_NOUNDEFS up, one bit each.
    const FLAGS: [&str; 28] = [
        "NOUNDEFS",
        "INCRLINK",
        "DYLDLINK",
        "BINDATLOAD",
        "PREBOUND",
        "SPLIT_SEGS",
        "LAZY_INIT",
        "TWOLEVEL",
        "FORCE_FLAT",
        "NOMULTIDEFS",
        "NOFIXPREBINDING",
        "PREBINDABLE",
        "ALLMODSBOUND",
        "SUBSECTIONS_VIA_SYMBOLS",
        "CANONICAL",
        "WEAK_DEFINES",
        "BINDS_TO_WEAK",
        "ALLOW_STACK_EXECUTION",
        "ROOT_SAFE",
        "SETUID_SAFE",
        "NO_REEXPORTED_DYLIBS",
        "PIE",
        "DEAD_STRIPPABLE_DYLIB",
        "HAS_TLV_DESCRIPTORS",
        "NO_HEAP_EXECUTION",
        "APP_EXTENSION_SAFE",
        "NLIST_OUTOFSYNC_WITH_DYLDINFO",
        "SIM_SUPPORT",
    ];
    if flags & 0x0fff_ffff != 0 {
        // The reference puts a bar before each name but the first in the table.
        text.push_str(", flags:<");
        for (bit, name) in FLAGS.iter().enumerate() {
            if flags >> bit & 1 != 0 {
                if bit != 0 {
                    text.push('|');
                }
                text.push_str(name);
            }
        }
        text.push('>');
    }
    Some(Match::new(text, MIME).extensions(extensions))
}

pub fn identify(input: &Input) -> Option<Match> {
    if !input.head.starts_with(b"\xca\xfe\xba\xbe") {
        return header(input.head);
    }
    // The fat_header and its fat_arch rows are big-endian. Java class files share
    // this magic number, and their version makes the same word 45 or more.
    let count = be32(input.head, 4)?;
    if !(1..45).contains(&count) {
        return None;
    }
    let plural = if count == 1 { "" } else { "s" };
    let mut text =
        format!("Mach-O universal binary with {count} architecture{plural}:").into_bytes();
    for i in 0..count as usize {
        let row = input.slice(8 + 20 * i as u64, 20)?;
        let (cpu, subtype, offset) = (be32(&row, 0)?, be32(&row, 4)?, be32(&row, 8)?);
        text.extend(if i == 0 { &b" ["[..] } else { b" [\n- " });
        text.extend(processor(cpu, subtype).into_bytes());
        if cpu == 0x0100_000c && subtype & 0x80ff_ffff == 0x8000_0002 {
            text.extend(format!(" (caps: {:#x})", subtype & 0x7fff_ffff).into_bytes());
        }
        if let Some(inner) = input
            .slice(offset.into(), 28)
            .and_then(|bytes| header(&bytes))
        {
            text.extend(b":\n- ");
            text.extend(inner.description);
        }
        text.push(b']');
    }
    Some(Match::new(text, MIME))
}
