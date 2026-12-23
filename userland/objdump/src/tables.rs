//! The reports on tables and bytes: -t, -T, -r, -R, -s, and -G.
use crate::{names, source::Source, View};
use bu_elf::{cli::*, versions::Versions, Elf, Section};
use std::io::Write;

pub fn symbols(v: &View, dynamic: bool, versions: &Versions, w: &mut dyn Write) -> Result {
    let e = v.e;
    writeln!(w, "{}SYMBOL TABLE:", if dynamic { "DYNAMIC " } else { "" })?;
    let kind = if dynamic { 11 } else { 2 };
    let Some(t) = e.sections.iter().find(|s| s.kind == kind) else {
        return writeln!(w, "no symbols");
    };
    let table = e.symbols(t).map_err(bad)?;
    for (i, s) in table.iter().enumerate().skip(1) {
        if e.machine == 183 && s.mapping() && !v.a.has("special-syms") {
            continue;
        }
        let section = e.section_name(s.shndx);
        if !v.selected(section) {
            continue;
        }
        let bind = match (s.bind(), s.shndx) {
            (2, _) => " w",
            (_, 0 | 0xfff2) => "  ",
            (0, _) => "l ",
            (10, _) => "u ",
            _ => "g ",
        };
        // The kinds that the first letters stand for leave the others blank.
        let flags = match (s.kind(), dynamic) {
            (3, _) => " d ",
            (4, _) => " df",
            (10, true) => "iD ",
            (10, false) => "i  ",
            (1, true) => " DO",
            (2, true) => " DF",
            (_, true) => " D ",
            (1, false) => "  O",
            (2, false) => "  F",
            _ => "   ",
        };
        // A common symbol has an alignment in place of an address.
        let (value, size) = match (s.shndx, e.sections.get(usize::from(s.shndx))) {
            (0xfff2, _) => (s.size, s.value),
            (1.., Some(home)) => (s.value.wrapping_add(v.shift(home)), s.size),
            _ => (s.value, s.size),
        };
        write!(w, "{value:016x} {bind}  {flags} ")?;
        w.write_all(&v.names.encode(section))?;
        write!(w, "\t{size:016x} ")?;
        if dynamic {
            version_column(w, versions, t, i)?;
        } else if e
            .sections
            .iter()
            .any(|s| s.kind == bu_elf::versions::VERSYM)
        {
            field(w, b"", 13)?
        }
        match s.other {
            0 => {}
            1 => write!(w, ".internal ")?,
            2 => write!(w, ".hidden ")?,
            3 => write!(w, ".protected ")?,
            other => write!(w, "0x{other:02x} ")?,
        }
        w.write_all(&v.names.show(if s.kind() == 3 { section } else { s.name }))?;
        writeln!(w)?
    }
    Ok(())
}

fn version_column(w: &mut dyn Write, versions: &Versions, t: &Section, i: usize) -> Result {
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

/// The relocations of each section, or those that the dynamic linker applies.
pub fn relocations(
    v: &View,
    dynamic: bool,
    versions: &Versions,
    mut source: Option<Source>,
    w: &mut dyn Write,
) -> Result {
    let e = v.e;
    const COLUMNS: &str = "OFFSET           TYPE              VALUE";
    if dynamic {
        writeln!(w, "DYNAMIC RELOCATION RECORDS\n{COLUMNS}")?
    }
    let labels = names::Labels::new(v)?;
    for s in e.sections.iter().filter(|s| matches!(s.kind, 4 | 9)) {
        if dynamic != (s.flags & 2 != 0) {
            continue;
        }
        let target = s.info as usize;
        if !dynamic {
            let name = e
                .sections
                .get(target)
                .ok_or_else(|| bad("bad relocation target"))?
                .name;
            if !v.selected(name) {
                continue;
            }
            write!(w, "RELOCATION RECORDS FOR [")?;
            w.write_all(&v.names.encode(name))?;
            writeln!(w, "]:\n{COLUMNS}")?;
        }
        for r in e.relocations(s).map_err(bad)? {
            if !(v.lo..v.hi).contains(&r.offset) {
                continue;
            }
            let code = e.sections.get(target).is_some_and(|s| s.flags & 4 != 0);
            if let Some(source) = source.as_mut().filter(|_| !dynamic && code) {
                source.show(v, &labels, target, r.offset.wrapping_add(v.adjust), w)?
            }
            write!(w, "{:016x} {:16}  ", r.offset, r.kind)?;
            w.write_all(&v.names.show(&names::relocated(e, versions, &r)))?;
            if let Some(n) = r.addend.filter(|x| *x != 0) {
                let sign = if n < 0 { '-' } else { '+' };
                write!(w, "{sign}{:#018x}", n.unsigned_abs())?
            }
            writeln!(w)?
        }
        if !dynamic {
            writeln!(w, "\n")?
        }
    }
    if dynamic {
        writeln!(w, "\n")?
    }
    Ok(())
}

pub fn contents(v: &View, w: &mut dyn Write) -> Result {
    for (i, s) in v.e.sections.iter().enumerate() {
        if !crate::shown(s) || !v.selected(s.name) || s.kind == 8 {
            continue;
        }
        let data = v.contents(i)?;
        let base = v.base(s);
        let start = (v.lo.saturating_sub(base) as usize).min(data.len());
        let end = (v.hi.saturating_sub(base) as usize).min(data.len());
        if start >= end {
            continue;
        }
        write!(w, "Contents of section ")?;
        w.write_all(&v.names.encode(s.name))?;
        write!(w, ":")?;
        if v.a.has("file-offsets") {
            write!(
                w,
                "  (Starting at file offset: {:#x})",
                s.offset + start as u64
            )?
        }
        writeln!(w)?;
        if s.compressed() && !v.a.has("decompress") {
            writeln!(w, " NOTE: This section is compressed, but its contents have NOT been expanded for this dump.")?
        }
        dump(w, &data[start..end], base.wrapping_add(start as u64), false)?
    }
    Ok(())
}

/// The names of the stab types ("The stabs debug format", appendix "Table of Stab Types").
fn stab(kind: u8) -> &'static str {
    match kind {
        0x20 => "GSYM",
        0x22 => "FNAME",
        0x24 => "FUN",
        0x26 => "STSYM",
        0x28 => "LCSYM",
        0x2a => "MAIN",
        0x2c => "ROSYM",
        0x30 => "PC",
        0x32 => "NSYMS",
        0x34 => "NOMAP",
        0x40 => "RSYM",
        0x42 => "M2C",
        0x44 => "SLINE",
        0x46 => "DSLINE",
        0x48 => "BSLINE",
        0x4a => "DEFD",
        0x4c => "FLINE",
        0x50 => "EHDECL",
        0x54 => "CATCH",
        0x60 => "SSYM",
        0x62 => "ENDM",
        0x64 => "SO",
        0x80 => "LSYM",
        0x82 => "BINCL",
        0x84 => "SOL",
        0xa0 => "PSYM",
        0xa2 => "EINCL",
        0xa4 => "ENTRY",
        0xc0 => "LBRAC",
        0xc2 => "EXCL",
        0xc4 => "SCOPE",
        0xe0 => "RBRAC",
        0xe2 => "BCOMM",
        0xe4 => "ECOMM",
        0xe8 => "ECOML",
        0xea => "WITH",
        0xfe => "LENG",
        _ => "",
    }
}

/// The entries of .stab. Each file starts with a header that says how long its strings are.
pub fn stabs(e: &Elf, w: &mut dyn Write) -> Result {
    let find = |name: &[u8]| {
        let index = e.sections.iter().position(|s| s.name == name)?;
        Some(e.contents(index).map_err(bad))
    };
    let (Some(data), Some(strings)) = (find(b".stab"), find(b".stabstr")) else {
        return Ok(());
    };
    let (data, strings) = (data?, strings?);
    writeln!(w, "Contents of .stab section:\n")?;
    write!(w, "Symnum n_type n_othr n_desc n_value  n_strx String\n\n")?;
    let (mut base, mut next) = (0u64, 0u64);
    for (i, r) in data.chunks_exact(12).enumerate() {
        let word = |at: usize| u32::from_le_bytes(r[at..at + 4].try_into().unwrap());
        let (string, kind, other) = (word(0), r[4], r[5]);
        let (extra, value) = (u16::from_le_bytes([r[6], r[7]]), word(8));
        let name = match (kind, stab(kind)) {
            (0, _) => "HdrSym".into(),
            (_, "") => kind.to_string(),
            (_, name) => name.into(),
        };
        write!(
            w,
            "{:<6} {name:<6} {other:<6} {extra:<6} {value:016x} {string:<6}",
            i as i64 - 1
        )?;
        if kind == 0 {
            (base, next) = (next, next + u64::from(value))
        } else {
            write!(w, " ")?;
            let text = bu_elf::string(&strings, base + u64::from(string));
            w.write_all(text.unwrap_or(b"*"))?
        }
        writeln!(w)?
    }
    writeln!(w)
}

#[test]
fn absent_and_local_version_columns() {
    use bu_elf::versions::VERSYM;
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
