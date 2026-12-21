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
        let kind = match tag {
            0 => "NULL",
            1 => "NEEDED",
            2 => "PLTRELSZ",
            3 => "PLTGOT",
            4 => "HASH",
            5 => "STRTAB",
            6 => "SYMTAB",
            7 => "RELA",
            8 => "RELASZ",
            9 => "RELAENT",
            10 => "STRSZ",
            11 => "SYMENT",
            12 => "INIT",
            13 => "FINI",
            14 => "SONAME",
            15 => "RPATH",
            16 => "SYMBOLIC",
            17 => "REL",
            18 => "RELSZ",
            19 => "RELENT",
            20 => "PLTREL",
            21 => "DEBUG",
            22 => "TEXTREL",
            23 => "JMPREL",
            24 => "BIND_NOW",
            25 => "INIT_ARRAY",
            26 => "FINI_ARRAY",
            27 => "INIT_ARRAYSZ",
            28 => "FINI_ARRAYSZ",
            29 => "RUNPATH",
            30 => "FLAGS",
            0x6ffffef5 => "GNU_HASH",
            0x6ffffffb => "FLAGS_1",
            _ => "UNKNOWN",
        };
        write!(w, " {tag:#018x} {:20} ", format!("({kind})"))?;
        match tag {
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
            2 | 8..=11 | 18 | 19 | 27 | 28 => writeln!(w, "{v} (bytes)")?,
            _ => writeln!(w, "{v:#x}")?,
        }
    }
    Ok(())
}
pub(super) fn notes(s: &Section, w: &mut dyn Write) -> Result {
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
