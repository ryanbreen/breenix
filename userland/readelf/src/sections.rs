//! The section headers, their details, and the section groups.
use super::*;
use bu_elf::contents::{compression_header, COMPRESSED};
use std::borrow::Cow;

/// The letter and the name of each flag, by bit.
const FLAGS: [(u32, char, &str); 14] = [
    (0, 'W', "WRITE"),
    (1, 'A', "ALLOC"),
    (2, 'X', "EXEC"),
    (4, 'M', "MERGE"),
    (5, 'S', "STRINGS"),
    (6, 'I', "INFO LINK"),
    (7, 'L', "LINK ORDER"),
    (8, 'O', "OS NONCONF"),
    (9, 'G', "GROUP"),
    (10, 'T', "TLS"),
    (11, 'C', "COMPRESSED"),
    (21, 'R', "GNU_RETAIN"),
    (24, 'D', "GNU_MBIND"),
    (31, 'E', "EXCLUDE"),
];
/// The systems whose binaries use the GNU meanings of the OS-specific flags.
fn gnu(e: &Elf) -> bool {
    matches!(e.bytes[7], 3 | 9)
}
fn flags(e: &Elf, s: &Section) -> impl Iterator<Item = (char, &'static str)> {
    let (value, gnu) = (s.flags, gnu(e));
    FLAGS
        .into_iter()
        .filter(move |(bit, ..)| value >> bit & 1 != 0)
        .map(move |(bit, letter, name)| match bit {
            21 | 24 if !gnu => ('o', "OS"),
            _ => (letter, name),
        })
}
fn kind(e: &Elf, s: &Section) -> Cow<'static, str> {
    Cow::Borrowed(match (e.machine, s.kind) {
        (_, 0) => "NULL",
        (_, 1) => "PROGBITS",
        (_, 2) => "SYMTAB",
        (_, 3) => "STRTAB",
        (_, 4) => "RELA",
        (_, 5) => "HASH",
        (_, 6) => "DYNAMIC",
        (_, 7) => "NOTE",
        (_, 8) => "NOBITS",
        (_, 9) => "REL",
        (_, 10) => "SHLIB",
        (_, 11) => "DYNSYM",
        (_, 14) => "INIT_ARRAY",
        (_, 15) => "FINI_ARRAY",
        (_, 16) => "PREINIT_ARRAY",
        (_, 17) => "GROUP",
        (_, 18) => "SYMTAB SECTION INDICES",
        (_, 19) => "RELR",
        (_, 0x60000001) => "ANDROID_REL",
        (_, 0x60000002) => "ANDROID_RELA",
        (_, 0x6fffff00) => "ANDROID_RELR",
        (_, 0x6ffffff5) => "GNU_ATTRIBUTES",
        (_, 0x6ffffff6) => "GNU_HASH",
        (_, 0x6ffffff7) => "GNU_LIBLIST",
        (_, bu_elf::versions::VERSYM) => "VERSYM",
        (_, bu_elf::versions::VERNEED) => "VERNEED",
        (_, bu_elf::versions::VERDEF) => "VERDEF",
        (183, 0x70000003) => "AARCH64_ATTRIBUTES",
        (62, 0x70000001) => "X86_64_UNWIND",
        (_, n @ 0x60000000..0x70000000) => return format!("LOOS+{:#x}", n - 0x60000000).into(),
        (_, n @ 0x70000000..0x80000000) => return format!("LOPROC+{:#x}", n - 0x70000000).into(),
        (_, n @ 0x80000000..) => return format!("LOUSER+{:#x}", n - 0x80000000).into(),
        (_, n) => return format!("{n:08x}: <unknown>").into(),
    })
}

/// Warn about what a linker or an assembler rarely means to write.
pub(super) fn check(e: &Elf, w: &mut dyn Write) -> Result {
    for s in e.sections.iter().filter(|s| s.kind == 1 && s.size == 0) {
        let name = s.name.escape_ascii();
        debug::warn(
            "readelf",
            w,
            format!("Section '{name}': has a size of zero - is this intended ?"),
        )?;
    }
    Ok(())
}

pub(super) fn report(v: &View, headers: bool, w: &mut dyn Write) -> Result {
    let e = v.e;
    if e.sections.is_empty() {
        return writeln!(w, "\nThere are no sections in {}.", v.file());
    }
    if !headers {
        if v.linked.is_some() {
            write!(w, "In {}: ", v.file())?;
        }
        writeln!(
            w,
            "There are {} section headers, starting at offset {:#x}:",
            e.sections.len(),
            e.shoff
        )?
    }
    write!(w, "\nSection Headers")?;
    if v.linked.is_some() {
        write!(w, " in {}", v.file())?;
    }
    writeln!(w, ":")?;
    if v.has(&["section-details"]) {
        return details(v, w);
    }
    if v.wide {
        writeln!(w,"  [Nr] Name              Type            Address          Off    Size   ES Flg Lk Inf Al")?
    } else {
        writeln!(w,"  [Nr] Name              Type             Address           Offset\n       Size              EntSize          Flags  Link  Info  Align")?
    }
    for (i, s) in e.sections.iter().enumerate() {
        let kind = kind(e, s);
        let fl: String = flags(e, s).map(|(letter, _)| letter).collect();
        write!(w, "  [{i:2}] ")?;
        if v.wide || s.name.len() <= 17 {
            field(w, s.name, 17)?
        } else {
            w.write_all(&s.name[..12])?;
            w.write_all(b"[...]")?
        }
        if v.wide {
            writeln!(
                w,
                " {kind:15} {:016x} {:06x} {:06x} {:02x} {fl:>3} {:2} {:3} {:2}",
                s.addr, s.offset, s.size, s.entsize, s.link, s.info, s.align
            )?
        } else {
            writeln!(w," {kind:15.15}  {:016x}  {:08x}\n       {:016x}  {:016x} {fl:>3}      {:2}   {:3}     {}",s.addr,s.offset,s.size,s.entsize,s.link,s.info,s.align)?
        }
    }
    writeln!(
        w,
        "Key to Flags:
  W (write), A (alloc), X (execute), M (merge), S (strings), I (info),
  L (link order), O (extra OS processing required), G (group), T (TLS),
  C (compressed), x (unknown), o (OS specific), E (exclude),
  {}D (mbind), p (processor specific)",
        if gnu(e) { "R (retain), " } else { "" }
    )
}

fn details(v: &View, w: &mut dyn Write) -> Result {
    writeln!(w, "  [Nr] Name")?;
    if v.wide {
        writeln!(
            w,
            "       Type            Address          Off    Size   ES   Lk Inf Al"
        )?
    } else {
        writeln!(w, "       Type              Address          Offset            Link\n       Size              EntSize          Info              Align")?
    }
    writeln!(w, "       Flags")?;
    for (i, s) in v.e.sections.iter().enumerate() {
        let kind = kind(v.e, s);
        write!(w, "  [{i:2}] ")?;
        w.write_all(s.name)?;
        if v.wide {
            writeln!(
                w,
                "\n       {kind:15} {:016x} {:06x} {:06x} {:02x}  {:2} {:3} {:2}",
                s.addr, s.offset, s.size, s.entsize, s.link, s.info, s.align
            )?
        } else {
            writeln!(
                w,
                "\n       {kind:15.15}  {:016x}  {:016x}  {}\n       {:016x} {:016x}  {:<16}  {}",
                s.addr, s.offset, s.link, s.size, s.entsize, s.info, s.align
            )?
        }
        let names: Vec<_> = flags(v.e, s).map(|(_, name)| name).collect();
        writeln!(w, "       [{:016x}]: {}", s.flags, names.join(", "))?;
        if s.flags & COMPRESSED != 0 {
            let (kind, size, align, _) = compression_header(s.data).map_err(bad)?;
            let kind: Cow<str> = match kind {
                1 => "ZLIB".into(),
                2 => "ZSTD".into(),
                n => format!("[<unknown>: {n:#x}]").into(),
            };
            writeln!(w, "       {kind}, {size:016x}, {align}")?
        }
    }
    Ok(())
}

pub(super) fn groups(v: &View, w: &mut dyn Write) -> Result {
    let e = v.e;
    let mut found = false;
    for (i, g) in e.sections.iter().enumerate().filter(|(_, s)| s.kind == 17) {
        found = true;
        let table = e
            .sections
            .get(g.link as usize)
            .ok_or_else(|| bad("invalid section group"))?;
        let symbols = e.symbols(table).map_err(bad)?;
        let sign = symbols
            .get(g.info as usize)
            .ok_or_else(|| bad("invalid section group"))?;
        let words: Vec<_> = g
            .data
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        let (kind, members) = words
            .split_first()
            .ok_or_else(|| bad("invalid section group"))?;
        let comdat = if kind & 1 != 0 { "COMDAT " } else { "" };
        write!(w, "\n{comdat}group section [{i:5}] `")?;
        w.write_all(g.name)?;
        write!(w, "' [")?;
        w.write_all(if sign.kind() == 3 {
            e.section_name(sign.shndx)
        } else {
            sign.name
        })?;
        writeln!(
            w,
            "] contains {} sections:\n   [Index]    Name",
            members.len()
        )?;
        for member in members {
            let section = e
                .sections
                .get(*member as usize)
                .ok_or_else(|| bad("invalid section group"))?;
            write!(w, "   [{member:5}]   ")?;
            w.write_all(section.name)?;
            writeln!(w)?
        }
    }
    if !found {
        writeln!(w, "\nThere are no section groups in {}.", v.file())?
    }
    Ok(())
}
