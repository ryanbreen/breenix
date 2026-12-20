//! Microsoft PE Format: images, and COFF object files.
use crate::{date, le16, le32, Input, Match};

/// Section "Machine Types".
fn machine(id: u16) -> String {
    let name = match id {
        0x14c => "Intel i386",
        0x166 => "MIPS R4000",
        0x1a2 => "Hitachi SH3",
        0x1c0 => "ARMv4",
        0x1c2 => "ARMv4T",
        0x1c4 => "ARMv7",
        0x1f0 => "PowerPC 32-bit (little-endian)",
        0x200 => "Intel Itanium",
        0x266 => "MIPS16",
        0xebc => "EFI byte code",
        0x5032 => "RISC-V 32-bit",
        0x5064 => "RISC-V 64-bit",
        0x6232 => "LoongArch 32-bit",
        0x6264 => "LoongArch 64-bit",
        0x8664 => "x86-64",
        0x9041 => "Mitsubishi M32R",
        0xa641 => "ARM64 (x86-64 ABI)",
        0xaa64 => "ARM64",
        _ => return format!("Unknown processor {id:#06x}"),
    };
    name.to_owned()
}

/// "MS-DOS Stub" puts the signature's offset at 3c. "COFF File Header",
/// "Optional Header", and "Windows Subsystem" give the fields after it.
pub fn image(input: &Input) -> Option<Match> {
    const MIME: &str = "application/vnd.microsoft.portable-executable";
    let head = input.head;
    if !head.starts_with(b"MZ") {
        return None;
    }
    let start = u64::from(le32(head, 0x3c)?);
    let signed = input.slice(start, 4).is_some_and(|s| s == b"PE\0\0");
    let coff = start.checked_add(4).and_then(|at| input.slice(at, 20));
    let Some(coff) = coff.filter(|_| signed) else {
        return Some(
            Match::new("MS-DOS executable, MZ for MS-DOS", "application/x-dosexec")
                .extensions("exe/com"),
        );
    };
    let (arch, sections) = (le16(&coff, 0)?, le16(&coff, 2)?);
    let (optional_len, flags) = (le16(&coff, 16)?, le16(&coff, 18)?);
    let optional = input
        .slice(start + 24, optional_len.into())
        .unwrap_or_default();
    let (kind, directories) = match le16(&optional, 0) {
        Some(0x10b) => ("PE32", 96),
        Some(0x20b) => ("PE32+", 112),
        // Images are required to have it ("Optional Header (Image Only)").
        _ => return Some(Match::new("PE unknown optional header", MIME)),
    };
    let library = flags & 0x2000 != 0;
    let windows = |system: &str, use_: &str| {
        let version = |at| le16(&optional, at).unwrap_or(0);
        let use_ = if library { "DLL" } else { use_ };
        format!("{system} {}.{:02} ({use_})", version(48), version(50))
    };
    let subsystem = le16(&optional, 68).unwrap_or(0);
    let (target, extensions) = match subsystem {
        1 => (windows("MS Windows", "native"), "exe/sys"),
        2 => (windows("MS Windows", "GUI"), "exe/scr"),
        3 => (windows("MS Windows", "console"), "exe/com"),
        7 => (windows("POSIX", "EXE"), "exe"),
        9 => (windows("MS Windows CE", "EXE"), "exe"),
        10 => ("EFI (application)".into(), "efi"),
        11 => ("EFI (boot service driver)".into(), "efi"),
        12 => ("EFI (runtime driver)".into(), "efi"),
        13 => ("EFI (ROM)".into(), "efi"),
        14 => ("XBOX".into(), ""),
        16 => (windows("MS Windows", "boot application"), "efi/exe"),
        0 => ("Unknown subsystem 0".into(), ""),
        _ => (format!("Unknown subsystem {subsystem:#x}"), ""),
    };
    let mut text = format!("{kind} executable for {target}, {}", machine(arch));
    // "Characteristics", and the CLR header in "Optional Header Data Directories".
    if flags & 0x0200 != 0 {
        text.push_str(" (stripped to external PDB)");
    }
    if flags & 0x1000 != 0 {
        text.push_str(" system file");
    }
    if le32(&optional, directories + 14 * 8).is_some_and(|at| at != 0) {
        text.push_str(" Mono/.Net assembly");
    }
    if sections > 1 {
        text.push_str(&format!(", {sections} sections"));
    }
    let extensions = if library { "dll" } else { extensions };
    Some(Match::new(text, MIME).extensions(extensions))
}

/// An object starts with the COFF header and has no optional one. It lacks a
/// signature, so the section table ("Section Table (Section Headers)") has to fit too.
pub fn object(input: &Input) -> Option<Match> {
    let head = input.head;
    let arch = le16(head, 0)?;
    if !matches!(arch, 0x14c | 0x8664 | 0xaa64) || le16(head, 16)? != 0 {
        return None;
    }
    let (sections, created) = (le16(head, 2)?, le32(head, 4)?);
    let (symbols_at, symbols) = (le32(head, 8)?, le32(head, 12)?);
    let table = input.slice(20, 40 * usize::from(sections))?;
    let names: Vec<_> = table
        .chunks_exact(40)
        .map(|row| {
            let end = row[..8].iter().position(|&b| b == 0).unwrap_or(8);
            &row[..end]
        })
        .collect();
    let readable = |name: &&[u8]| !name.is_empty() && name.iter().all(u8::is_ascii_graphic);
    if names.is_empty() || !names.iter().all(readable) {
        return None;
    }
    let mut text = format!("{} COFF object file", machine(arch));
    if symbols != 0 {
        text.push_str(", not stripped");
    }
    text.push_str(&format!(", {sections} section"));
    if sections != 1 {
        text.push('s');
    }
    if symbols != 0 {
        text.push_str(&format!(
            ", symbol offset={symbols_at:#x}, {symbols} symbols"
        ));
    }
    if created != 0 {
        text.push_str(&format!(", created {}", date(created)));
    }
    for (place, name) in ["1st", "2nd"].iter().zip(names) {
        let name = std::str::from_utf8(name).ok()?;
        text.push_str(&format!(", {place} section name \"{name}\""));
    }
    Some(Match::new(text, "application/x-coff").extensions("o/obj/lib"))
}
