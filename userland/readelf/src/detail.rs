use super::*;
pub(super) fn segments(e: &Elf, w: &mut dyn Write, wide: bool, headers: bool) -> Result {
    if e.programs.is_empty() {
        return writeln!(w, "\nThere are no program headers in this file.");
    }
    if !headers {
        writeln!(w,"\nElf file type is {}\nEntry point {:#x}\nThere are {} program headers, starting at offset {}",file_kind(e),e.entry,e.programs.len(),e.phoff)?
    }
    writeln!(w, "\nProgram Headers:")?;
    if wide {
        writeln!(w,"  Type           Offset   VirtAddr           PhysAddr           FileSiz  MemSiz   Flg Align")?
    } else {
        writeln!(w,"  Type           Offset             VirtAddr           PhysAddr\n                 FileSiz            MemSiz              Flags  Align")?
    }
    for p in &e.programs {
        let t = match p.kind {
            0 => "NULL",
            1 => "LOAD",
            2 => "DYNAMIC",
            3 => "INTERP",
            4 => "NOTE",
            6 => "PHDR",
            7 => "TLS",
            0x6474e550 => "GNU_EH_FRAME",
            0x6474e551 => "GNU_STACK",
            0x6474e552 => "GNU_RELRO",
            0x6474e553 => "GNU_PROPERTY",
            _ => "UNKNOWN",
        };
        let flags: String = "RWE"
            .chars()
            .enumerate()
            .map(|(i, c)| if p.flags & (4 >> i) != 0 { c } else { ' ' })
            .collect();
        if wide {
            writeln!(
                w,
                "  {t:14} {:#08x} {:#018x} {:#018x} {:#08x} {:#08x} {flags} {:#x}",
                p.offset, p.addr, p.paddr, p.filesz, p.memsz, p.align
            )?
        } else {
            writeln!(w,"  {t:14} {:#018x} {:#018x} {:#018x}\n                 {:#018x} {:#018x}  {flags}    {:#x}",p.offset,p.addr,p.paddr,p.filesz,p.memsz,p.align)?
        }
        if p.kind == 3 {
            write!(w, "      [Requesting program interpreter: ")?;
            w.write_all(string(p.data, 0).map_err(bad)?)?;
            writeln!(w, "]")?
        }
    }
    if !e.sections.is_empty() {
        writeln!(w, "\n Section to Segment mapping:\n  Segment Sections...")?;
        for (i, p) in e.programs.iter().enumerate() {
            write!(w, "   {i:02}     ")?;
            for s in &e.sections {
                if s.flags & 2 != 0
                    // TLS NOBITS takes space only in the per-thread image.
                    && (p.kind != 7 || s.flags & 0x400 != 0)
                    && (p.kind == 7 || s.flags & 0x400 == 0 || s.kind != 8)
                    && s.addr >= p.addr
                    && (s.addr - p.addr)
                        .checked_add(s.size)
                        .is_some_and(|end| end <= p.memsz)
                    && s.size != 0
                {
                    w.write_all(s.name)?;
                    write!(w, " ")?
                }
            }
            writeln!(w)?
        }
    }
    Ok(())
}
pub(super) fn dynamic(e: &Elf, w: &mut dyn Write) -> Result {
    let entries = e.dynamic().map_err(bad)?;
    if entries.is_empty() {
        return writeln!(w, "\nThere is no dynamic section in this file.");
    }
    let offset = e
        .programs
        .iter()
        .find(|p| p.kind == 2)
        .map(|p| p.offset)
        .or_else(|| e.sections.iter().find(|s| s.kind == 6).map(|s| s.offset))
        .unwrap_or_default();
    writeln!(w,"\nDynamic section at offset {offset:#x} contains {} entries:\n  Tag        Type                         Name/Value",entries.len())?;
    let strings = e.dynstr(&entries);
    for (tag, v) in entries {
        // System V ABI for AArch64, "AArch64 specific dynamic array tags".
        // The processor range has different meanings on other machines.
        let kind = match (e.machine, tag) {
            (183, 0x70000001) => "AARCH64_BTI_PLT",
            (183, 0x70000003) => "AARCH64_PAC_PLT",
            (183, 0x70000005) => "AARCH64_VARIANT_PCS",
            (_, 0x6ffffef6) => "TLSDESC_PLT",
            (_, 0x6ffffef7) => "TLSDESC_GOT",
            _ => bu_elf::dynamic_tag(tag),
        };
        write!(w, " {tag:#018x} {:20} ", format!("({kind})"))?;
        match tag {
            0x70000001 | 0x70000003 if e.machine == 183 => writeln!(w)?,
            1 | 14 | 15 | 29 => {
                write!(
                    w,
                    "{}: [",
                    match tag {
                        1 => "Shared library",
                        14 => "Library soname",
                        15 => "Library rpath",
                        _ => "Library runpath",
                    }
                )?;
                w.write_all(string(strings.map_err(bad)?, v).map_err(bad)?)?;
                writeln!(w, "]")?
            }
            20 if matches!(v, 7 | 17) => writeln!(w, "{}", bu_elf::dynamic_tag(v))?,
            0x6ffffff9 | 0x6ffffffa | 0x6ffffffd | 0x6fffffff => writeln!(w, "{v}")?,
            30 => {
                let mut flags = Vec::new();
                for (i, name) in ["ORIGIN", "SYMBOLIC", "TEXTREL", "BIND_NOW", "STATIC_TLS"]
                    .iter()
                    .enumerate()
                {
                    if v & (1 << i) != 0 {
                        flags.push(*name);
                    }
                }
                writeln!(w, "{}", flags.join(" "))?
            }
            0x6ffffffb => {
                write!(w, "Flags:")?;
                let mut remaining = v;
                for (bit, flag) in [
                    (1, "NOW"),
                    (2, "GLOBAL"),
                    (4, "GROUP"),
                    (8, "NODELETE"),
                    (16, "LOADFLTR"),
                    (32, "INITFIRST"),
                    (64, "NOOPEN"),
                    (128, "ORIGIN"),
                    (256, "DIRECT"),
                    (0x400, "INTERPOSE"),
                    (0x800, "NODEFLIB"),
                    (0x1000, "NODUMP"),
                    (0x08000000, "PIE"),
                ] {
                    if v & bit != 0 {
                        write!(w, " {flag}")?;
                        remaining &= !bit;
                    }
                }
                if remaining != 0 {
                    write!(w, " {remaining:#x}")?;
                }
                writeln!(w)?
            }
            2 | 8..=11 | 18 | 19 | 27 | 28 | 33 | 35 | 37 => writeln!(w, "{v} (bytes)")?,
            _ => writeln!(w, "{v:#x}")?,
        }
    }
    Ok(())
}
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

pub(super) fn notes(machine: u16, s: &Section, w: &mut dyn Write, wide: bool) -> Result {
    let mut b = s.data;
    write!(w, "\nDisplaying notes found in: ")?;
    w.write_all(s.name)?;
    writeln!(w, "\n  Owner                Data size \tDescription")?;
    while b.len() >= 12 {
        let word = |i| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
        let (n, d, t) = (word(0), word(4), word(8));
        let start = 12 + n.next_multiple_of(4);
        let owner = b
            .get(12..12 + n)
            .ok_or_else(|| bad("short note"))?
            .strip_suffix(&[0])
            .unwrap_or(&b[12..12 + n]);
        let desc = b.get(start..start + d).ok_or_else(|| bad("short note"))?;
        write!(w, "  ")?;
        field(w, owner, 20)?;
        write!(w, " {d:#010x}\t")?;
        if machine == 183 && owner == b"GNU" && t == 5 {
            properties(desc, w, wide)?;
            b = &b[start + d..];
            continue;
        }
        if owner == b"GNU" && t == 1 && d == 16 {
            let os = match word(start) {
                0 => "Linux",
                1 => "Hurd",
                2 => "Solaris",
                3 => "FreeBSD",
                _ => "Unknown",
            };
            writeln!(
                w,
                "NT_GNU_ABI_TAG (ABI version tag)\n    OS: {os}, ABI: {}.{}.{}",
                word(start + 4),
                word(start + 8),
                word(start + 12)
            )?;
            b = &b[start + d..];
            continue;
        }
        if owner == b"GNU" && t == 3 {
            write!(
                w,
                "NT_GNU_BUILD_ID (unique build ID bitstring)\n    Build ID: "
            )?
        } else {
            write!(w, "type {t:#x}: ")?
        }
        for byte in desc {
            write!(w, "{byte:02x}")?
        }
        writeln!(w)?;
        b = b.get(start + d.next_multiple_of(4)..).unwrap_or_default();
    }
    Ok(())
}
