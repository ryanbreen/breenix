//! The reports on the file as a whole: -f, -p, and -h.
use crate::View;
use bu_elf::{
    cli::*,
    contents::{compression_header, gnu_compression},
    versions::Versions,
    Elf, Section,
};
use std::io::Write;

pub fn format(e: &Elf) -> (&'static str, &'static str) {
    match e.machine {
        183 => ("elf64-littleaarch64", "aarch64"),
        62 => ("elf64-x86-64", "i386:x86-64"),
        _ => ("elf64-little", "UNKNOWN!"),
    }
}

pub fn file(v: &View, w: &mut dyn Write) -> Result {
    let e = v.e;
    let holds = |kinds: [u32; 2]| e.sections.iter().any(|s| kinds.contains(&s.kind));
    let mut flags = 0;
    let mut names = vec![];
    for (mask, label, on) in [
        (1, "HAS_RELOC", e.kind == 1 && holds([4, 9])),
        (2, "EXEC_P", e.kind == 2),
        (16, "HAS_SYMS", holds([2, 11])),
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
        "architecture: {}, flags 0x{flags:08x}:\n{}\nstart address {:#018x}",
        format(e).1,
        names.join(", "),
        e.entry
    )
}

pub fn private(v: &View, versions: &Versions, w: &mut dyn Write) -> Result {
    let e = v.e;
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
        writeln!(
            w,
            "{t:>8} off    {:#018x} vaddr {:#018x} paddr {:#018x} align 2**{}
         filesz {:#018x} memsz {:#018x} flags {flags}",
            p.offset,
            p.addr,
            p.paddr,
            p.align.max(1).ilog2(),
            p.filesz,
            p.memsz
        )?
    }
    // A file of debugging data keeps the segment, but not the table in it.
    let empty = |s: &Section| s.kind == 8 && s.name == b".dynamic";
    let entries = if e.sections.iter().any(empty) {
        Vec::new()
    } else {
        e.dynamic().map_err(bad)?
    };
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
            w.write_all(bu_elf::string(e.dynstr(&entries).map_err(bad)?, val).map_err(bad)?)?;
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
    Ok(())
}

/// Sections whose addresses count bytes, whatever the machine's unit is.
pub fn debugging(s: &Section) -> bool {
    let names: [&[u8]; 6] = [
        b".debug",
        b".zdebug",
        b".gnu.debuglto_.debug_",
        b".gnu.linkonce.wi.",
        b".line",
        b".stab",
    ];
    s.flags & 2 == 0 && (names.iter().any(|n| s.name.starts_with(n)) || s.name == b".gdb_index")
}

pub fn sections(v: &View, w: &mut dyn Write) -> Result {
    let e = v.e;
    let wide = v.a.has("wide");
    let listed = || {
        e.sections
            .iter()
            .enumerate()
            .filter(|(_, s)| crate::shown(s))
            .enumerate()
    };
    let column = if wide {
        listed().map(|(_, (_, s))| s.name.len()).max().unwrap_or(0)
    } else {
        0
    }
    .max(13);
    writeln!(
        w,
        "Sections:\nIdx {:column$} Size      VMA               LMA               File off  Algn{}",
        "Name",
        if wide { "  Flags" } else { "" }
    )?;
    for (idx, (i, s)) in listed() {
        if !v.selected(s.name) {
            continue;
        }
        let addr = v.base(s);
        let lma = e
            .programs
            .iter()
            .find(|p| p.kind == 1 && s.addr >= p.addr && s.addr - p.addr < p.memsz)
            .map_or(addr, |p| s.addr.wrapping_sub(p.addr).wrapping_add(p.paddr));
        let packed = s.compressed();
        let (size, align) = if let Some((size, _)) = gnu_compression(s.name, s.data) {
            (size, s.align)
        } else if packed {
            let (_, size, align, _) = compression_header(s.data).map_err(bad)?;
            (size, align)
        } else {
            (s.size, s.align)
        };
        write!(w, "{idx:3} ")?;
        field(w, &v.names.encode(s.name), column)?;
        write!(
            w,
            " {size:08x}  {addr:016x}  {lma:016x}  {:08x}  2**{}",
            s.offset,
            align.max(1).ilog2()
        )?;
        let (alloc, held) = (s.flags & 2 != 0, s.kind != 8);
        let relocated = e.kind == 1
            && e.sections
                .iter()
                .any(|r| matches!(r.kind, 4 | 9) && r.info as usize == i && r.size > 0);
        let debug = debugging(s);
        let group = s.kind == 17;
        let mut properties = vec![];
        for (on, label) in [
            (held, "CONTENTS"),
            (alloc, "ALLOC"),
            (alloc && held, "LOAD"),
            (relocated, "RELOC"),
            (s.flags & 1 == 0, "READONLY"),
            (s.flags & 4 != 0, "CODE"),
            (s.flags & 6 == 2 && held, "DATA"),
            (debug, "DEBUGGING"),
            (s.flags & 0x8000_0000 != 0, "EXCLUDE"),
            (s.flags & 0x400 != 0, "THREAD_LOCAL"),
            (group, "GROUP"),
            (group, "LINK_ONCE_DISCARD"),
            (debug, "OCTETS"),
            (packed, "COMPRESSED"),
        ] {
            if on {
                properties.push(label)
            }
        }
        writeln!(
            w,
            "{}{}",
            if wide { "  " } else { "\n                  " },
            properties.join(", ")
        )?;
    }
    Ok(())
}
