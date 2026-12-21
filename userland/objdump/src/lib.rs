#![forbid(unsafe_code)]
use bu_elf::{cli::*, Elf};
use std::{ffi::OsString, io::Write, process::ExitCode};
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run(
        "objdump",
        env!("CARGO_PKG_VERSION"),
        argv,
        &[
            Spec::new("archive-headers", Some('a'), Arg::Flag),
            Spec::new("file-headers", Some('f'), Arg::Flag),
            Spec::new("section-headers", Some('h'), Arg::Flag),
            Spec::new("headers", None, Arg::Flag),
            Spec::new("private-headers", Some('p'), Arg::Flag),
            Spec::new("all-headers", Some('x'), Arg::Flag),
            Spec::new("syms", Some('t'), Arg::Flag),
            Spec::new("dynamic-syms", Some('T'), Arg::Flag),
            Spec::new("reloc", Some('r'), Arg::Flag),
            Spec::new("dynamic-reloc", Some('R'), Arg::Flag),
            Spec::new("full-contents", Some('s'), Arg::Flag),
            Spec::new("section", Some('j'), Arg::Required),
            Spec::new("demangle", Some('C'), Arg::Optional),
            Spec::new("disassemble", Some('d'), Arg::Optional),
            Spec::new("disassemble-all", Some('D'), Arg::Flag),
            Spec::new("source", Some('S'), Arg::Flag),
            Spec::new("file-offsets", Some('F'), Arg::Flag),
            Spec::new("start-address", None, Arg::Required),
            Spec::new("stop-address", None, Arg::Required),
            Spec::new("adjust-vma", None, Arg::Required),
            Spec::new("special-syms", None, Arg::Flag),
            Spec::new("wide", Some('w'), Arg::Flag),
            Spec::new("help", Some('H'), Arg::Flag),
            Spec::new("version", Some('V'), Arg::Flag),
        ],
        r#"Usage: objdump [OPTIONS] FILE ...
  -a               show member attributes in archives
  -f, -h, -p, -x   file, section, private, or all headers
  -t, -T, -C       symbols, dynamic symbols, or decoded C++ names
  -r, -R           relocations or dynamic relocations
  -s, -j NAME      dump bytes or select a section
  -d, -D, -S       disassembly is unavailable"#,
        execute,
    )
}

fn execute(a: &Args, w: &mut dyn Write) -> Result {
    if a.last(&["disassemble", "disassemble-all", "source"])
        .is_some()
    {
        return Err(bad("disassembly is not available in this build"));
    }
    if a.0.options.is_empty() {
        return Err(bad("select at least one operation"));
    }
    let number = |k, default| -> Result<u64> {
        let Some(v) = a.get(k) else {
            return Ok(default);
        };
        let v = std::str::from_utf8(v).map_err(|_| bad("invalid address"))?;
        let (sign, v) = v.strip_prefix('-').map_or((false, v), |n| (true, n));
        let n = if let Some(n) = v.strip_prefix("0x") {
            u64::from_str_radix(n, 16)
        } else {
            v.parse()
        }
        .map_err(|_| bad("invalid address"))?;
        Ok(if sign { n.wrapping_neg() } else { n })
    };
    let lo = number("start-address", 0)?;
    let hi = number("stop-address", u64::MAX)?;
    let adj = number("adjust-vma", 0)?;
    let selected = |name: &[u8]| {
        !a.has("section")
            || a.0
                .options
                .iter()
                .any(|o| o.name == "section" && o.value.unwrap().as_encoded_bytes() == name)
    };
    let all = a.has("all-headers");
    let report = ArchiveReport::Members;
    objects(a, w, report, |e: &Elf, file, archive, w| {
        let versions = if all || a.has("private-headers") || a.has("dynamic-syms") {
            e.versions().map_err(bad)?
        } else {
            Default::default()
        };
        let (format, arch) = match e.machine {
            183 => ("elf64-littleaarch64", "aarch64"),
            62 => ("elf64-x86-64", "i386:x86-64"),
            _ => ("elf64-little", "UNKNOWN!"),
        };
        writeln!(w)?;
        w.write_all(file)?;
        writeln!(w, ":     file format {format}")?;
        if let Some((_, header)) = archive.filter(|_| a.has("archive-headers") || all) {
            header.write(w)?;
        }
        let mut failed = false;
        if all || a.has("file-headers") {
            let mut flags = 0;
            let mut names = vec![];
            for (mask, label, on) in [
                (
                    1,
                    "HAS_RELOC",
                    e.kind == 1 && e.sections.iter().any(|s| matches!(s.kind, 4 | 9)),
                ),
                (2, "EXEC_P", e.kind == 2),
                (
                    16,
                    "HAS_SYMS",
                    e.sections.iter().any(|s| matches!(s.kind, 2 | 11)),
                ),
                (64, "DYNAMIC", e.kind == 3),
                (256, "D_PAGED", matches!(e.kind, 2 | 3)),
            ] {
                if on {
                    flags |= mask;
                    names.push(label)
                }
            }
            writeln!(
                w,
                "architecture: {arch}, flags 0x{flags:08x}:\n{}\nstart address {:#018x}",
                names.join(", "),
                e.entry.wrapping_add(adj)
            )?;
        }
        if all || a.has("private-headers") {
            if !e.programs.is_empty() {
                writeln!(w, "\nProgram Header:")?
            }
            for p in &e.programs {
                let t = match p.kind {
                    1 => "LOAD",
                    2 => "DYNAMIC",
                    3 => "INTERP",
                    4 => "NOTE",
                    6 => "PHDR",
                    7 => "TLS",
                    0x6474e550 => "EH_FRAME",
                    0x6474e551 => "STACK",
                    0x6474e552 => "RELRO",
                    // The pinned objdump prints PT_GNU_PROPERTY numerically.
                    0x6474e553 => "0x6474e553",
                    _ => "UNKNOWN",
                };
                let flags: String = "rwx"
                    .chars()
                    .enumerate()
                    .map(|(i, c)| if p.flags & (4 >> i) != 0 { c } else { '-' })
                    .collect();
                writeln!(w,"{t:>8} off    {:#018x} vaddr {:#018x} paddr {:#018x} align 2**{}\n         filesz {:#018x} memsz {:#018x} flags {flags}",p.offset,p.addr,p.paddr,p.align.max(1).ilog2(),p.filesz,p.memsz)?
            }
            let entries = e.dynamic().map_err(bad)?;
            if !entries.is_empty() {
                writeln!(w, "\nDynamic Section:")?
            }
            for &(tag, val) in &entries {
                if tag == 0 {
                    break;
                }
                match bu_elf::dynamic_tag(tag) {
                    "UNKNOWN" => write!(w, "  {tag:<#20x} ")?,
                    name => write!(w, "  {name:20} ")?,
                }
                if matches!(tag, 1 | 14 | 15 | 29) {
                    w.write_all(
                        bu_elf::string(e.dynstr(&entries).map_err(bad)?, val).map_err(bad)?,
                    )?;
                    writeln!(w)?
                } else {
                    writeln!(w, "{val:#018x}")?
                }
            }
            if !versions.definitions.is_empty() {
                writeln!(w, "\nVersion definitions:")?;
                for d in &versions.definitions {
                    write!(w, "{} {:#04x} {:#010x} ", d.index, d.flags, d.hash)?;
                    w.write_all(d.name)?;
                    if !d.parents.is_empty() {
                        write!(w, "\n\t")?;
                        for (_, parent) in &d.parents {
                            w.write_all(parent)?;
                            write!(w, " ")?;
                        }
                    }
                    writeln!(w)?;
                }
            }
            if !versions.needs.is_empty() {
                writeln!(w, "\nVersion References:")?;
                for need in &versions.needs {
                    write!(w, "  required from ")?;
                    w.write_all(need.file)?;
                    writeln!(w, ":")?;
                    for v in &need.requirements {
                        write!(w, "    {:#010x} {:#04x} {:02} ", v.hash, v.flags, v.index)?;
                        w.write_all(v.name)?;
                        writeln!(w)?;
                    }
                }
            }
            if e.machine == 183 {
                writeln!(
                    w,
                    "private flags = {:#x}:",
                    u32::from_le_bytes(e.bytes[48..52].try_into().unwrap())
                )?
            }
        }
        writeln!(w)?;
        if all || a.has("section-headers") || a.has("headers") {
            writeln!(w,"Sections:\nIdx Name          Size      VMA               LMA               File off  Algn")?;
            for (idx, (i, s)) in e
                .sections
                .iter()
                .enumerate()
                .filter(|(_, s)| s.visible())
                .enumerate()
            {
                if !selected(s.name) {
                    continue;
                }
                let addr = s.addr.wrapping_add(adj);
                let lma = e
                    .programs
                    .iter()
                    .find(|p| p.kind == 1 && s.addr >= p.addr && s.addr - p.addr < p.memsz)
                    .map_or(addr, |p| addr.wrapping_sub(p.addr).wrapping_add(p.paddr));
                write!(w, "{idx:3} ")?;
                field(w, s.name, 13)?;
                write!(
                    w,
                    " {:08x}  {addr:016x}  {lma:016x}  {:08x}  2**{}",
                    s.size,
                    s.offset,
                    s.align.max(1).ilog2()
                )?;
                let mut properties = vec![];
                for (on, label) in [
                    (s.kind != 8, "CONTENTS"),
                    (s.flags & 2 != 0, "ALLOC"),
                    (s.flags & 2 != 0 && s.kind != 8, "LOAD"),
                    (
                        e.sections
                            .iter()
                            .any(|r| matches!(r.kind, 4 | 9) && r.info as usize == i),
                        "RELOC",
                    ),
                    (s.flags & 1 == 0, "READONLY"),
                    (s.flags & 4 != 0, "CODE"),
                    (s.flags & 6 == 2 && s.kind != 8, "DATA"),
                    (s.name.starts_with(b".debug"), "DEBUGGING"),
                ] {
                    if on {
                        properties.push(label)
                    }
                }
                writeln!(
                    w,
                    "{}{}",
                    if a.has("wide") {
                        "  "
                    } else {
                        "\n                  "
                    },
                    properties.join(", ")
                )?;
            }
        }
        for (kind, enabled) in [(2, all || a.has("syms")), (11, a.has("dynamic-syms"))] {
            if !enabled {
                continue;
            }
            writeln!(
                w,
                "{}SYMBOL TABLE:",
                if kind == 11 { "DYNAMIC " } else { "" }
            )?;
            if let Some(t) = e.sections.iter().find(|s| s.kind == kind) {
                for (i, s) in e.symbols(t).map_err(bad)?.iter().enumerate().skip(1) {
                    if e.machine == 183 && s.mapping() && !a.has("special-syms") {
                        continue;
                    }
                    let section = e.section_name(s.shndx);
                    let bind = match (s.bind(), s.shndx) {
                        (2, _) => " w",
                        (_, 0) => "  ",
                        (0, _) => "l ",
                        _ => "g ",
                    };
                    let flags = match s.kind() {
                        3 => "d ",
                        4 => "df",
                        _ => match (kind == 11, s.kind()) {
                            (true, 1) => "DO",
                            (true, 2) => "DF",
                            (true, _) => "D ",
                            (false, 1) => " O",
                            (false, 2) => " F",
                            _ => "  ",
                        },
                    };
                    write!(w, "{:016x} {bind}   {flags} ", s.value)?;
                    w.write_all(section)?;
                    write!(w, "\t{:016x} ", s.size)?;
                    if kind == 11 {
                        version_column(w, &versions, t, i)?;
                    }
                    let name = if s.kind() == 3 { section } else { s.name };
                    if a.has("demangle") {
                        w.write_all(&bu_demangle::demangle(name, true))?
                    } else {
                        w.write_all(name)?
                    }
                    writeln!(w)?
                }
            } else {
                if kind == 11 {
                    let mut err = std::io::stderr().lock();
                    err.write_all(b"objdump: ")?;
                    err.write_all(file)?;
                    writeln!(err, ": not a dynamic object")?;
                    failed = true
                }
                writeln!(w, "no symbols")?;
            }
            writeln!(w, "\n")?
        }
        for s in e.sections.iter().filter(|s| matches!(s.kind, 4 | 9)) {
            let dynamic = s.flags & 2 != 0;
            if dynamic && !a.has("dynamic-reloc") || !dynamic && !all && !a.has("reloc") {
                continue;
            }
            let name = e
                .sections
                .get(s.info as usize)
                .ok_or_else(|| bad("bad relocation target"))?
                .name;
            if !selected(name) {
                continue;
            }
            if dynamic {
                writeln!(w, "DYNAMIC RELOCATION RECORDS")?
            } else {
                write!(w, "RELOCATION RECORDS FOR [")?;
                w.write_all(name)?;
                writeln!(w, "]:")?
            }
            writeln!(w, "OFFSET           TYPE              VALUE")?;
            for r in e.relocations(s).map_err(bad)? {
                if !(lo..hi).contains(&r.offset) {
                    continue;
                }
                write!(w, "{:016x} {:17} ", r.offset, r.kind)?;
                if let Some(sym) = r.symbol {
                    w.write_all(if sym.kind() == 3 {
                        e.section_name(sym.shndx)
                    } else {
                        sym.name
                    })?
                } else {
                    write!(w, "*ABS*")?
                }
                if let Some(v) = r.addend.filter(|x| *x != 0) {
                    write!(
                        w,
                        "{}{:#018x}",
                        if v < 0 { '-' } else { '+' },
                        v.unsigned_abs()
                    )?
                }
                writeln!(w)?
            }
            writeln!(w, "\n")?;
        }
        if a.has("full-contents") {
            for s in e
                .sections
                .iter()
                .filter(|s| s.visible() && selected(s.name))
            {
                let base = s.addr.wrapping_add(adj);
                let start = lo.saturating_sub(base) as usize;
                let end = (hi.saturating_sub(base) as usize).min(s.data.len());
                if start >= end {
                    continue;
                }
                write!(w, "Contents of section ")?;
                w.write_all(s.name)?;
                if a.has("file-offsets") {
                    write!(w, " (starting at offset: {:#x})", s.offset + start as u64)?
                }
                writeln!(w, ":")?;
                dump(
                    w,
                    &s.data[start..end],
                    base.wrapping_add(start as u64),
                    false,
                )?
            }
        }
        if failed {
            Err(bad(""))
        } else {
            Ok(())
        }
    })
}

fn version_column(
    w: &mut dyn Write,
    versions: &bu_elf::versions::Versions,
    t: &bu_elf::Section,
    i: usize,
) -> Result {
    let mut label = Vec::new();
    let Some(raw) = versions.symbol_index(t, i) else {
        return Ok(());
    };
    match versions.lookup(raw) {
        None if raw & 0x7fff == 0 => (),
        Some(v) if v.hidden || v.imported => {
            label.push(b'(');
            label.extend(v.name);
            label.push(b')');
        }
        version => {
            label.push(b' ');
            label.extend(version.map_or(b"Base".as_slice(), |v| v.name));
        }
    }
    field(w, &label, 12)?;
    write!(w, " ")
}

#[test]
fn absent_and_local_version_columns() {
    use bu_elf::{versions::VERSYM, Section};
    let mut header = [0u8; 64];
    header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    header[20] = 1;
    header[52] = 64;
    let mut e = Elf::parse(&header).unwrap();
    e.sections.push(Section {
        kind: 11,
        size: 48,
        entsize: 24,
        ..Section::default()
    });
    let mut out = Vec::new();
    version_column(&mut out, &e.versions().unwrap(), &e.sections[0], 0).unwrap();
    e.sections.push(Section {
        kind: VERSYM,
        size: 4,
        data: &[0, 0, 1, 0],
        ..Section::default()
    });
    let versions = e.versions().unwrap();
    for i in 0..2 {
        version_column(&mut out, &versions, &e.sections[0], i).unwrap();
    }
    assert_eq!(out, b"              Base        ");
}
