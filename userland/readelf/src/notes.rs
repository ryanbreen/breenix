//! Note sections and segments.
use super::*;

// GNU_PROPERTY_AARCH64_FEATURE_1_AND has a 32-bit payload. ELF64 pads
// each property to eight bytes, independently of the note header.
fn properties(mut desc: &[u8], w: &mut dyn Write, wide: bool) -> Result {
    write!(
        w,
        "NT_GNU_PROPERTY_TYPE_0{}      Properties: ",
        if wide { '\t' } else { '\n' }
    )?;
    while !desc.is_empty() {
        let Some((header, rest)) = desc.split_first_chunk::<8>() else {
            return Err(bad("short property header"));
        };
        let kind = u32::from_le_bytes(header[..4].try_into().unwrap());
        let size = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        let (data, next) = rest
            .split_at_checked(size.next_multiple_of(8))
            .ok_or_else(|| bad("short property data"))?;
        match kind {
            1 if size == 8 => write!(
                w,
                "stack size: {:#x}",
                u64::from_le_bytes(data.try_into().unwrap())
            )?,
            2 if size == 0 => write!(w, "no copy on protected")?,
            3 if size == 0 => write!(w, "memory seal")?,
            0xb0008000 | 0xc0000000 => {
                let (label, flags): (_, &[(u32, &str)]) = if kind == 0xb0008000 {
                    ("1_needed", &[(1, "indirect external access")])
                } else {
                    ("AArch64 feature", &[(1, "BTI"), (2, "PAC"), (4, "GCS")])
                };
                write!(w, "{label}: ")?;
                if size != 4 {
                    write!(w, "<corrupt length: {size:#x}>")?;
                } else {
                    let mut bits = u32::from_le_bytes(data[..4].try_into().unwrap());
                    let mut sep = "";
                    for &(mask, name) in flags {
                        if bits & mask != 0 {
                            write!(w, "{sep}{name}")?;
                            bits &= !mask;
                            sep = ", ";
                        }
                    }
                    if bits != 0 {
                        write!(w, "{sep}<unknown: {bits:x}>")?;
                    }
                }
            }
            _ => {
                let category = match kind {
                    0xc0000000..=0xdfffffff => "processor-specific",
                    0xe0000000.. => "application-specific",
                    _ => "unknown",
                };
                write!(w, "<{category} type {kind:#x} data: ")?;
                for byte in &data[..size] {
                    write!(w, "{byte:02x} ")?;
                }
                write!(w, ">")?;
            }
        }
        desc = next;
        if !desc.is_empty() {
            write!(w, "{}", if wide { ", " } else { "\n\t" })?;
        }
    }
    writeln!(w)
}

#[test]
fn linked_properties() {
    let mut desc = Vec::new();
    for (kind, size, value) in [
        (1u32, 8u32, 0x100000u64),
        (3, 0, 0),
        (0xb0008000, 4, 1),
        (0xc0000000, 8, 1),
        (0xc0000002, 4, 1),
    ] {
        desc.extend(kind.to_le_bytes());
        desc.extend(size.to_le_bytes());
        if size != 0 {
            desc.extend(value.to_le_bytes());
        }
    }
    let mut out = Vec::new();
    properties(&desc, &mut out, true).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        concat!(
            "NT_GNU_PROPERTY_TYPE_0\t      Properties: stack size: 0x100000, memory seal, ",
            "1_needed: indirect external access, AArch64 feature: <corrupt length: 0x8>, ",
            "<processor-specific type 0xc0000002 data: 01 00 00 00 >\n"
        )
    );
}

pub(super) fn report(v: &View, w: &mut dyn Write) -> Result {
    if !v.e.sections.is_empty() {
        for s in v.e.sections.iter().filter(|s| s.kind == 7) {
            section(v, s, w)?
        }
        return Ok(());
    }
    for p in v.e.programs.iter().filter(|p| p.kind == 4) {
        writeln!(
            w,
            "\nDisplaying notes found at file offset {:#010x} with length {:#010x}:",
            p.offset, p.filesz
        )?;
        rows(v, p.data, w)?
    }
    Ok(())
}

pub(super) fn section(v: &View, s: &Section, w: &mut dyn Write) -> Result {
    match &v.linked {
        Some(name) => write!(w, "In linked file '{name}': ")?,
        None => writeln!(w)?,
    }
    write!(w, "Displaying notes found in: ")?;
    w.write_all(s.name)?;
    writeln!(w)?;
    rows(v, s.data, w)
}

fn rows(v: &View, mut data: &[u8], w: &mut dyn Write) -> Result {
    writeln!(w, "  Owner                Data size \tDescription")?;
    while let Some((header, rest)) = data.split_first_chunk::<12>() {
        let word = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
        let (name, size, kind) = (word(0) as usize, word(4) as usize, word(8));
        let short = || bad("short note");
        let owner = rest.get(..name).ok_or_else(short)?;
        let owner = owner.strip_suffix(&[0]).unwrap_or(owner);
        let rest = rest.get(name.next_multiple_of(4)..).ok_or_else(short)?;
        let desc = rest.get(..size).ok_or_else(short)?;
        write!(w, "  ")?;
        field(w, owner, 20)?;
        write!(w, " {size:#010x}\t")?;
        if v.e.machine == 183 && owner == b"GNU" && kind == 5 {
            properties(desc, w, v.wide)?;
        } else {
            note(v, owner, kind, desc, w)?;
        }
        data = rest.get(size.next_multiple_of(4)..).unwrap_or_default();
    }
    Ok(())
}

fn note(v: &View, owner: &[u8], kind: u32, desc: &[u8], w: &mut dyn Write) -> Result {
    let title = match (owner, kind) {
        (b"GNU", 1) => "NT_GNU_ABI_TAG (ABI version tag)",
        (b"GNU", 2) => "NT_GNU_HWCAP (DSO-supplied software HWCAP info)",
        (b"GNU", 3) => "NT_GNU_BUILD_ID (unique build ID bitstring)",
        (b"GNU", 4) => "NT_GNU_GOLD_VERSION (gold version)",
        (b"Go", 4) => "GO BUILDID",
        (b"GNU", _) => "",
        (_, 1) => "NT_VERSION (version)",
        (_, 2) => "NT_ARCH (architecture)",
        _ => "",
    };
    if title.is_empty() {
        write!(w, "Unknown note type: ({kind:#010x})")?
    } else {
        write!(w, "{title}")?
    }
    let word = |i: usize| {
        let bytes = desc.get(4 * i..4 * i + 4);
        bytes.map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let hex = |separator| {
        let bytes: Vec<_> = desc.iter().map(|b| format!("{b:02x}{separator}")).collect();
        bytes.concat()
    };
    let details = match (owner, kind, word(0), word(1), word(2), word(3)) {
        (b"GNU", 1, Some(os), Some(major), Some(minor), Some(patch)) => {
            let names = [
                "Linux", "Hurd", "Solaris", "FreeBSD", "NetBSD", "Syllable", "NaCl",
            ];
            let os = names.get(os as usize).unwrap_or(&"Unknown");
            format!("    OS: {os}, ABI: {major}.{minor}.{patch}")
        }
        (b"GNU", 2, Some(count), Some(mask), ..) => {
            format!("      Hardware Capabilities: num entries: {count}, enabled mask: {mask:x}")
        }
        (b"GNU", 3, ..) => format!("    Build ID: {}", hex("")),
        (b"GNU", 4, ..) => format!("    Version: {}", desc.escape_ascii()),
        _ if desc.is_empty() => String::new(),
        (b"GNU", ..) => format!("    Description data: {}", hex(" ")),
        _ => format!("   description data: {}", hex(" ")),
    };
    match (v.wide, details.is_empty()) {
        (true, _) => writeln!(w, "\t{details}"),
        (_, true) => writeln!(w),
        _ => writeln!(w, "\n{details}"),
    }
}
