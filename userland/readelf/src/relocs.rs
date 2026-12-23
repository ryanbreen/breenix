//! Relocations, from the sections or from the dynamic segment.
use super::*;
use bu_elf::Relocation;

pub(super) fn report(v: &View, w: &mut dyn Write) -> Result {
    if v.a.has("use-dynamic") {
        return dynamic(v, w);
    }
    let mut found = false;
    for (i, s) in v.e.sections.iter().enumerate() {
        if matches!(s.kind, 4 | 9 | 19) {
            found = true;
            table(v, i, w)?
        }
    }
    if found {
        return Ok(());
    }
    // DT_RELA, DT_REL, DT_JMPREL, and DT_RELR.
    let entries = v.e.dynamic().map_err(bad)?;
    if entries
        .iter()
        .any(|(tag, _)| matches!(tag, 7 | 17 | 23 | 36))
    {
        writeln!(w, "\nThere are no static relocations in {}.\nTo see the dynamic relocations add --use-dynamic to the command line.", v.file())
    } else {
        writeln!(w, "\nThere are no relocations in {}.", v.file())
    }
}

pub(super) fn table(v: &View, index: usize, w: &mut dyn Write) -> Result {
    let s = &v.e.sections[index];
    if s.kind == 19 {
        return relr::report(v, s, w);
    }
    let found = v.e.relocations(s).map_err(bad)?;
    v.title(w, "Relocation section", "relocation section")?;
    w.write_all(s.name)?;
    writeln!(
        w,
        "' at offset {:#x} contains {} {}:",
        s.offset,
        found.len(),
        symbols::entries(found.len())
    )?;
    let table = v.e.sections.get(s.link as usize);
    let version = |i| v.versions.symbol(table?, i);
    rows(v, &version, &found, s.kind == 4, w)
}

/// The relocations that the dynamic linker applies, found as it finds them.
fn dynamic(v: &View, w: &mut dyn Write) -> Result {
    let entries = v.e.dynamic().map_err(bad)?;
    let get = |tag| entries.iter().find(|e| e.0 == tag).map(|e| e.1);
    let symbols = v.e.dynamic_symbols().map_err(bad)?.unwrap_or_default();
    let mut found = false;
    for (name, address, size, rela) in [
        ("REL", 17, 18, false),
        ("RELA", 7, 8, true),
        ("RELR", 36, 35, false),
        // DT_PLTREL holds the tag of the kind of table that DT_JMPREL points to.
        ("PLT", 23, 2, get(20) == Some(7)),
    ] {
        let (Some(address), Some(size @ 1..)) = (get(address), get(size)) else {
            continue;
        };
        found = true;
        let (offset, data) =
            v.e.image(address)
                .ok_or_else(|| bad("invalid dynamic relocation table"))?;
        writeln!(
            w,
            "\n'{name}' relocation section at offset {offset:#x} contains {size} bytes:"
        )?;
        if name == "RELR" {
            continue;
        }
        let data = data
            .get(..size as usize)
            .ok_or_else(|| bad("invalid dynamic relocation table"))?;
        rows(
            v,
            &|i| v.versions.dynamic(i),
            &v.e.rows(data, rela, &symbols).map_err(bad)?,
            rela,
            w,
        )?;
    }
    if !found {
        writeln!(w, "\nThere are no dynamic relocations in {}.", v.file())?;
    }
    Ok(())
}

fn rows(
    v: &View,
    version: symbols::Finder,
    rows: &[Relocation],
    rela: bool,
    w: &mut dyn Write,
) -> Result {
    if v.wide {
        write!(w,"    Offset             Info             Type               Symbol's Value  Symbol's Name")?
    } else {
        write!(
            w,
            "  Offset          Info           Type           Sym. Value    Sym. Name"
        )?
    }
    writeln!(w, "{}", if rela { " + Addend" } else { "" })?;
    for r in rows {
        if v.wide {
            write!(w, "{:016x}  {:016x} {:22} ", r.offset, r.info, r.kind)?
        } else {
            write!(w, "{:012x}  {:012x} {:17.17} ", r.offset, r.info, r.kind)?
        }
        if let Some(sym) = r.symbol {
            let raw = if sym.kind() == 3 {
                v.e.section_name(sym.shndx)
            } else {
                sym.name
            };
            let name = v.names.show(raw);
            // The value of an indirect function is known only when its resolver runs.
            if sym.kind() == 10 {
                field(w, &[&name[..], b"()"].concat(), 16)?;
                write!(w, " ")?;
            } else {
                write!(w, "{:016x} ", sym.value)?;
            }
            if !v.wide && name.len() > 22 {
                w.write_all(&name[..17])?;
                w.write_all(b"[...]")?;
            } else {
                w.write_all(&name)?;
            }
            let index = (r.info >> 32) as usize;
            if let Some(version) = version(index) {
                let mut suffix = Vec::new();
                version.suffix(&mut suffix, false);
                w.write_all(&suffix)?;
            }
        } else if let Some(n) = r.addend {
            writeln!(w, "{:19}{n:x}", "")?;
            continue;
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
