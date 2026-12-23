//! Symbol tables, from the sections, the dynamic segment, or an LTO object.
use super::*;
use bu_elf::{versions::Version, Symbol};

pub(super) fn report(v: &View, ordinary: bool, w: &mut dyn Write) -> Result {
    let e = v.e;
    // --dyn-syms alone reads the section, whatever -D says.
    let using = v.a.has("use-dynamic");
    let dynamic = using && ordinary;
    if dynamic || !using && e.sections.is_empty() {
        let symbols = if dynamic {
            e.dynamic_symbols().map_err(bad)?
        } else {
            None
        };
        let Some(symbols) = symbols else {
            return writeln!(
                w,
                "\nDynamic symbol information is not available for displaying symbols."
            );
        };
        writeln!(
            w,
            "\nSymbol table for image contains {} {}:",
            symbols.len(),
            entries(symbols.len())
        )?;
        return rows(v, &|i| v.versions.dynamic(i), &symbols, w);
    }
    for (i, s) in e.sections.iter().enumerate() {
        if s.kind == 11 || s.kind == 2 && ordinary {
            table(v, i, w)?
        }
    }
    Ok(())
}
pub(super) fn entries(count: usize) -> &'static str {
    if count == 1 {
        "entry"
    } else {
        "entries"
    }
}

pub(super) fn table(v: &View, index: usize, w: &mut dyn Write) -> Result {
    let s = &v.e.sections[index];
    let symbols = v.e.symbols(s).map_err(bad)?;
    v.title(w, "Symbol table", "symbol section")?;
    w.write_all(s.name)?;
    writeln!(
        w,
        "' contains {} {}:",
        symbols.len(),
        entries(symbols.len())
    )?;
    rows(v, &|i| v.versions.symbol(s, i), &symbols, w)
}

/// Finds the version of the symbol with an index.
pub(super) type Finder<'a, 'f> = &'f dyn Fn(usize) -> Option<Version<'a>>;

fn rows(v: &View, version: Finder, symbols: &[Symbol], w: &mut dyn Write) -> Result {
    let extra = v.a.last(&["extra-sym-info", "no-extra-sym-info"]) == Some("extra-sym-info");
    let columns = if extra {
        "Vis+Other Ndx(SecName) Name [+ Version Info]"
    } else {
        "Vis      Ndx Name"
    };
    writeln!(w, "   Num:    Value          Size Type    Bind   {columns}")?;
    let width = if v.wide || extra { None } else { Some(21) };
    for (i, sym) in symbols.iter().enumerate() {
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
        let size = match v.a.get("sym-base") {
            Some(b"16") => format!("{:#07x}", sym.size),
            Some(b"8") => format!("{:o}", sym.size),
            None | Some(b"0") if sym.size > 99999 => format!("{:#x}", sym.size),
            _ => sym.size.to_string(),
        };
        write!(
            w,
            "{i:6}: {:016x} {size:>5} {kind:7} {bind:6} {vis:7}",
            sym.value
        )?;
        // STO_AARCH64_VARIANT_PCS, AAELF64 "Symbol Table".
        match (v.e.machine, sym.other & !3) {
            (_, 0) => {}
            (183, 0x80) => write!(w, " [VARIANT_PCS] ")?,
            (_, other) => write!(w, " [<other>: {other:x}] ")?,
        }
        let (index, section) = match sym.shndx {
            0 => ("UND".into(), None),
            65521 => ("ABS".into(), None),
            65522 => ("COM".into(), None),
            i => (i.to_string(), v.e.sections.get(i as usize)),
        };
        write!(w, " {index:>4} ")?;
        if extra {
            let name = section.map_or(vec![], |s| [b"(", s.name, b")"].concat());
            field(w, &name, 9)?;
            write!(w, " ")?;
        }
        let raw = match section {
            Some(section) if sym.kind() == 3 => section.name,
            _ if sym.kind() == 3 && v.e.sections.is_empty() => b"",
            _ => sym.name,
        };
        let mut suffix = Vec::new();
        if let Some(version) = version(i) {
            if sym.shndx != 0xfff1 || version.name != raw {
                version.suffix(&mut suffix, true);
            }
        }
        let silent = v.a.has("silent-truncation");
        name(w, &v.names.show(raw), &suffix, width, silent)?;
        writeln!(w)?
    }
    Ok(())
}

fn name(
    w: &mut dyn Write,
    name: &[u8],
    suffix: &[u8],
    width: Option<usize>,
    silent: bool,
) -> Result {
    // Cut between characters, not inside one.
    let cut = |end: usize| {
        let inside = |i: &usize| name.get(*i).is_some_and(|b| b & 0xc0 == 0x80);
        let end = (0..=end).rev().find(|i| !inside(i)).unwrap_or(0);
        &name[..end]
    };
    match width.map(|width| width.saturating_sub(suffix.len())) {
        Some(room) if name.len() > room && silent => w.write_all(cut(room))?,
        Some(room) if name.len() > room => {
            w.write_all(cut(room.saturating_sub(5)))?;
            w.write_all(b"[...]")?
        }
        _ => w.write_all(name)?,
    }
    w.write_all(suffix)
}

/// The symbols that GCC keeps for a linker plugin: the name, the group key, the kind,
/// the visibility, the size, and the slot of each.
pub(super) fn lto(v: &View, w: &mut dyn Write) -> Result {
    for (i, s) in v.e.sections.iter().enumerate() {
        if !s.name.starts_with(b".gnu.lto_.symtab.") {
            continue;
        }
        let data = v.e.contents(i).map_err(bad)?;
        v.title(w, "LTO Symbol table", "LTO symbol section")?;
        w.write_all(s.name)?;
        writeln!(
            w,
            "' contains:\n  Comdat_Key       Kind  Visibility     Size      Slot Name"
        )?;
        let mut rest = &data[..];
        while !rest.is_empty() {
            let short = || bad("truncated LTO symbol table");
            let name = string(rest, 0).map_err(|_| short())?;
            let key = string(rest, name.len() as u64 + 1).map_err(|_| short())?;
            let tail = &rest[name.len() + key.len() + 2..];
            let (row, next) = tail.split_at_checked(14).ok_or_else(short)?;
            let kind = ["DEF", "WEAKDEF", "UNDEF", "WEAKUNDEF", "COMMON"];
            let vis = ["DEFAULT", "PROTECTED", "INTERNAL", "HIDDEN"];
            let word = |list: &[&'static str], i: u8| *list.get(i as usize).unwrap_or(&"<unknown>");
            let key = if key.is_empty() { b"-" } else { key };
            write!(
                w,
                "  {:>10} {:>10} {:>11} {:08x}  {:08x} _",
                String::from_utf8_lossy(key),
                word(&kind, row[0]),
                word(&vis, row[1]),
                u64::from_le_bytes(row[2..10].try_into().unwrap()),
                u32::from_le_bytes(row[10..].try_into().unwrap())
            )?;
            w.write_all(name)?;
            writeln!(w)?;
            rest = next;
        }
    }
    Ok(())
}

#[test]
fn long_version_suffix_limits_short_names() {
    let mut out = Vec::new();
    name(&mut out, b"errno", b"@GLIBC_PRIVATE (18)", Some(21), false).unwrap();
    assert_eq!(out, b"[...]@GLIBC_PRIVATE (18)");
}
