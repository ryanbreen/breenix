use bu_elf::{cli::*, Elf};
use std::{ffi::OsString, io::Write, process::ExitCode};
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run(
        "readelf",
        env!("CARGO_PKG_VERSION"),
        argv,
        &[
            Spec::new("file-header", Some('h'), Arg::Flag),
            Spec::new("program-headers", Some('l'), Arg::Flag),
            Spec::new("segments", None, Arg::Flag),
            Spec::new("section-headers", Some('S'), Arg::Flag),
            Spec::new("sections", None, Arg::Flag),
            Spec::new("headers", Some('e'), Arg::Flag),
            Spec::new("all", Some('a'), Arg::Flag),
            Spec::new("symbols", Some('s'), Arg::Flag),
            Spec::new("syms", None, Arg::Flag),
            Spec::new("dyn-syms", None, Arg::Flag),
            Spec::new("relocs", Some('r'), Arg::Flag),
            Spec::new("dynamic", Some('d'), Arg::Flag),
            Spec::new("notes", Some('n'), Arg::Flag),
            Spec::new("wide", Some('W'), Arg::Flag),
            Spec::new("hex-dump", Some('x'), Arg::Required),
            Spec::new("string-dump", Some('p'), Arg::Required),
            Spec::new("demangle", Some('C'), Arg::Optional),
            Spec::new("no-demangle", None, Arg::Flag),
            Spec::new("sym-base", None, Arg::Required),
            Spec::new("help", Some('H'), Arg::Flag),
            Spec::new("version", Some('v'), Arg::Flag),
            Spec::new("section-groups", Some('g'), Arg::Flag),
            Spec::new("version-info", Some('V'), Arg::Flag),
            Spec::new("arch-specific", Some('A'), Arg::Flag),
            Spec::new("unwind", Some('u'), Arg::Flag),
            Spec::new("silent-truncation", Some('T'), Arg::Flag),
        ],
        r#"Usage: readelf [OPTIONS] FILE ...
  -h, -l, -S, -e   file, program, section, or all headers
  -s, --dyn-syms   symbol tables or dynamic symbols
  -d, -r, -n       dynamic entries, relocations, or notes
  -x SEC, -p SEC   hexadecimal bytes or strings by section name or number
  -W, -C           wide columns or decoded C++ names"#,
        execute,
    )
}

use bu_elf::{string, Section};
fn execute(a: &Args, w: &mut dyn Write) -> Result {
    if a.0.operands.is_empty() || a.0.options.is_empty() {
        return Err(bad("select an operation and a file"));
    }
    each(a, w, |e, path, w| {
        if a.0.operands.len() > 1 {
            write!(w, "\nFile: ")?;
            w.write_all(path)?;
            writeln!(w)?
        }
        let all = a.has("all");
        let headers = all || a.has("headers");
        let wide = a.has("wide");
        if headers || a.has("file-header") {
            header(e, w)?
        }
        if headers || a.has("section-headers") || a.has("sections") {
            sections(e, w, wide, headers)?
        }
        if headers || a.has("program-headers") || a.has("segments") {
            segments(e, w, wide, headers)?
        }
        if all || a.has("section-groups") {
            let mut groups = e.sections.iter().filter(|s| s.kind == 17).peekable();
            if groups.peek().is_none() {
                writeln!(w, "\nThere are no section groups in this file.")?
            }
            for g in groups {
                write!(w, "\nSection group ")?;
                w.write_all(g.name)?;
                writeln!(w, " has {} members", g.data.len().saturating_sub(4) / 4)?
            }
        }
        if all || a.has("dynamic") {
            dynamic(e, w)?
        }
        if all || a.has("relocs") {
            let mut found = false;
            for s in e.sections.iter().filter(|s| matches!(s.kind, 4 | 9)) {
                found = true;
                relocs(e, s, w, wide)?
            }
            if !found {
                writeln!(w, "\nThere are no relocations in this file.")?
            }
        }
        if all || a.has("unwind") {
            writeln!(
                w,
                "\nThe decoding of unwind sections for machine type {} is not currently supported.",
                if e.machine == 183 {
                    "AArch64"
                } else {
                    "Advanced Micro Devices X86-64"
                }
            )?
        }
        if all || a.has("symbols") || a.has("syms") || a.has("dyn-syms") {
            for s in &e.sections {
                if s.kind == 11 || s.kind == 2 && (all || a.has("symbols") || a.has("syms")) {
                    symbols(a, e, s, w)?
                }
            }
        }
        if all || a.has("version-info") {
            if let Some(s) = e.section(b".gnu.version") {
                writeln!(
                    w,
                    "\nVersion symbols section '.gnu.version' contains {} entries:",
                    s.size / 2
                )?;
                for v in s.data.chunks_exact(2) {
                    write!(w, " {:4x}", u16::from_le_bytes([v[0], v[1]]))?
                }
                writeln!(w)?
            } else {
                writeln!(w, "\nNo version information found in this file.")?
            }
        }
        for opt in &a.0.options {
            if matches!(opt.name, "string-dump" | "hex-dump") {
                let name = opt.value.unwrap().as_encoded_bytes();
                let (i, s) = e
                    .sections
                    .iter()
                    .enumerate()
                    .find(|(i, s)| s.name == name || i.to_string().as_bytes() == name)
                    .ok_or_else(|| bad("section not found"))?;
                let hex = opt.name == "hex-dump";
                write!(
                    w,
                    "\n{} dump of section '",
                    if hex { "Hex" } else { "String" }
                )?;
                w.write_all(s.name)?;
                writeln!(w, "':")?;
                if hex {
                    if e.sections
                        .iter()
                        .any(|r| matches!(r.kind, 4 | 9) && r.info as usize == i)
                    {
                        writeln!(w," NOTE: This section has relocations against it, but these have NOT been applied to this dump.")?
                    }
                    dump(w, s.data, s.addr, true)?;
                } else {
                    let mut pos = 0;
                    for str in s.data.split(|b| *b == 0) {
                        if let Some(j) = str.iter().position(|b| (32..127).contains(b)) {
                            write!(w, "  [{:6x}]  ", pos + j)?;
                            w.write_all(&str[j..])?;
                            writeln!(w)?
                        }
                        pos += str.len() + 1;
                    }
                }
                writeln!(w)?;
            }
        }
        if all || a.has("notes") {
            for s in e.sections.iter().filter(|s| s.kind == 7) {
                notes(s, w)?
            }
        }
        Ok(())
    })
}
fn file_kind(e: &Elf) -> &'static str {
    match e.kind {
        1 => "REL (Relocatable file)",
        2 => "EXEC (Executable file)",
        3 if e.programs.iter().any(|p| p.kind == 3) => "DYN (Position-Independent Executable file)",
        3 => "DYN (Shared object file)",
        4 => "CORE (Core file)",
        _ => "NONE (None)",
    }
}
fn header(e: &Elf, w: &mut dyn Write) -> Result {
    write!(w, "ELF Header:\n  Magic:   ")?;
    for b in &e.bytes[..16] {
        write!(w, "{b:02x} ")?
    }
    let abi = match e.bytes[7] {
        0 => "UNIX - System V",
        3 => "UNIX - GNU",
        9 => "UNIX - FreeBSD",
        _ => "<unknown>",
    };
    let machine = match e.machine {
        183 => "AArch64",
        62 => "Advanced Micro Devices X86-64",
        _ => "<unknown>",
    };
    writeln!(
        w,
        "
  Class:                             ELF64
  Data:                              2's complement, little endian
  Version:                           1 (current)
  OS/ABI:                            {abi}
  ABI Version:                       {}
  Type:                              {}
  Machine:                           {machine}
  Version:                           0x1
  Entry point address:               {:#x}
  Start of program headers:          {} (bytes into file)
  Start of section headers:          {} (bytes into file)
  Flags:                             {:#x}
  Size of this header:               64 (bytes)
  Size of program headers:           {} (bytes)
  Number of program headers:         {}
  Size of section headers:           {} (bytes)
  Number of section headers:         {}
  Section header string table index: {}",
        e.bytes[8],
        file_kind(e),
        e.entry,
        e.phoff,
        e.shoff,
        u32::from_le_bytes(e.bytes[48..52].try_into().unwrap()),
        e.bytes[54],
        e.programs.len(),
        e.bytes[58],
        e.sections.len(),
        e.shstrndx
    )
}
fn sections(e: &Elf, w: &mut dyn Write, wide: bool, headers: bool) -> Result {
    if e.sections.is_empty() {
        return writeln!(w, "\nThere are no sections in this file.");
    }
    if !headers {
        writeln!(
            w,
            "There are {} section headers, starting at offset {:#x}:",
            e.sections.len(),
            e.shoff
        )?
    }
    writeln!(w, "\nSection Headers:")?;
    if wide {
        writeln!(w,"  [Nr] Name              Type            Address          Off    Size   ES Flg Lk Inf Al")?
    } else {
        writeln!(w,"  [Nr] Name              Type             Address           Offset\n       Size              EntSize          Flags  Link  Info  Align")?
    }
    for (i, s) in e.sections.iter().enumerate() {
        let kind = match s.kind {
            0 => "NULL",
            1 => "PROGBITS",
            2 => "SYMTAB",
            3 => "STRTAB",
            4 => "RELA",
            5 => "HASH",
            6 => "DYNAMIC",
            7 => "NOTE",
            8 => "NOBITS",
            9 => "REL",
            10 => "SHLIB",
            11 => "DYNSYM",
            14 => "INIT_ARRAY",
            15 => "FINI_ARRAY",
            16 => "PREINIT_ARRAY",
            17 => "GROUP",
            18 => "SYMTAB SECTION INDICES",
            19 => "RELR",
            0x6ffffff6 => "GNU_HASH",
            0x6fffffff => "VERSYM",
            0x6ffffffe => "VERNEED",
            0x6ffffffd => "VERDEF",
            _ => "UNKNOWN",
        };
        let fl: String = [
            (0, 'W'),
            (1, 'A'),
            (2, 'X'),
            (4, 'M'),
            (5, 'S'),
            (6, 'I'),
            (7, 'L'),
            (8, 'O'),
            (9, 'G'),
            (10, 'T'),
            (11, 'C'),
            (31, 'E'),
        ]
        .into_iter()
        .filter_map(|(n, c)| (s.flags & (1u64 << n) != 0).then_some(c))
        .collect();
        write!(w, "  [{i:2}] ")?;
        field(w, s.name, 17)?;
        if wide {
            writeln!(
                w,
                " {kind:15} {:016x} {:06x} {:06x} {:02x} {fl:>3} {:2} {:3} {:2}",
                s.addr, s.offset, s.size, s.entsize, s.link, s.info, s.align
            )?
        } else {
            writeln!(w," {kind:16} {:016x}  {:08x}\n       {:016x}  {:016x} {fl:>3}      {:2}   {:3}     {}",s.addr,s.offset,s.size,s.entsize,s.link,s.info,s.align)?
        }
    }
    writeln!(
        w,
        "Key to Flags:
  W (write), A (alloc), X (execute), M (merge), S (strings), I (info),
  L (link order), O (extra OS processing required), G (group), T (TLS),
  C (compressed), x (unknown), o (OS specific), E (exclude),
  D (mbind), p (processor specific)"
    )
}
fn symbols(a: &Args, e: &Elf, s: &Section, w: &mut dyn Write) -> Result {
    let syms = e.symbols(s).map_err(bad)?;
    write!(w, "\nSymbol table '")?;
    w.write_all(s.name)?;
    writeln!(
        w,
        "' contains {} entries:\n   Num:    Value          Size Type    Bind   Vis      Ndx Name",
        syms.len()
    )?;
    for (i, sym) in syms.iter().enumerate() {
        let bind = match sym.bind() {
            0 => "LOCAL",
            1 => "GLOBAL",
            2 => "WEAK",
            10 => "UNIQUE",
            _ => "UNKNOWN",
        };
        let kind = match sym.kind() {
            0 => "NOTYPE",
            1 => "OBJECT",
            2 => "FUNC",
            3 => "SECTION",
            4 => "FILE",
            5 => "COMMON",
            6 => "TLS",
            10 => "IFUNC",
            _ => "UNKNOWN",
        };
        let vis = ["DEFAULT", "INTERNAL", "HIDDEN", "PROTECTED"][(sym.other & 3) as usize];
        let idx = match sym.shndx {
            0 => "UND".into(),
            65521 => "ABS".into(),
            65522 => "COM".into(),
            i => i.to_string(),
        };
        let size = match a.get("sym-base") {
            Some(b"16") => format!("{:#x}", sym.size),
            Some(b"8") => format!("0{:o}", sym.size),
            _ => sym.size.to_string(),
        };
        write!(
            w,
            "{i:6}: {:016x} {size:>5} {kind:7} {bind:6} {vis:8} {idx:>3} ",
            sym.value
        )?;
        let raw = if sym.kind() == 3 {
            e.section_name(sym.shndx)
        } else {
            sym.name
        };
        let decoded;
        let name = if a.last(&["demangle", "no-demangle"]) == Some("demangle") {
            decoded = bu_demangle::demangle(raw, true);
            decoded.as_slice()
        } else {
            raw
        };
        if !a.has("wide") && name.len() > 21 {
            w.write_all(&name[..16])?;
            w.write_all(b"[...]")?
        } else {
            w.write_all(name)?
        }
        writeln!(w)?
    }
    Ok(())
}
fn relocs(e: &Elf, s: &Section, w: &mut dyn Write, wide: bool) -> Result {
    let rows = e.relocations(s).map_err(bad)?;
    write!(w, "\nRelocation section '")?;
    w.write_all(s.name)?;
    writeln!(
        w,
        "' at offset {:#x} contains {} {}:",
        s.offset,
        rows.len(),
        if rows.len() == 1 { "entry" } else { "entries" }
    )?;
    if wide {
        write!(w,"    Offset             Info             Type               Symbol's Value  Symbol's Name")?
    } else {
        write!(
            w,
            "  Offset          Info           Type           Sym. Value    Sym. Name"
        )?
    }
    writeln!(w, "{}", if s.kind == 4 { " + Addend" } else { "" })?;
    for r in rows {
        if wide {
            write!(w, "{:016x}  {:016x} {:22} ", r.offset, r.info, r.kind)?
        } else {
            write!(w, "{:012x}  {:012x} {:15.15} ", r.offset, r.info, r.kind)?
        }
        if let Some(sym) = r.symbol {
            write!(w, "{:016x} ", sym.value)?;
            w.write_all(if sym.kind() == 3 {
                e.section_name(sym.shndx)
            } else {
                sym.name
            })?
        }
        if let Some(n) = r.addend {
            write!(
                w,
                " {} {:x}",
                if n < 0 { "-" } else { "+" },
                n.unsigned_abs()
            )?
        }
        writeln!(w)?
    }
    Ok(())
}
mod detail;
use detail::*;
