use super::*;
use bu_elf::versions::{VERDEF, VERNEED, VERSYM};

fn flags(value: u16) -> &'static str {
    match value {
        0 => "none",
        1 => "BASE",
        2 => "WEAK",
        3 => "BASE | WEAK",
        _ => "<unknown>",
    }
}
fn offset(pos: usize) -> String {
    if pos == 0 {
        "000000".into()
    } else {
        format!("{pos:#06x}")
    }
}

fn version_name(w: &mut dyn Write, name: &[u8]) -> Result {
    // GNU uses a signed field width for the closing parenthesis.
    w.write_all(b"(")?;
    w.write_all(name)?;
    field(w, b")", 12usize.abs_diff(name.len()))
}

#[test]
fn long_version_names_keep_row_spacing() {
    let mut out = Vec::new();
    version_name(&mut out, b"LIBSELINUX_1.0").unwrap();
    version_name(&mut out, b"GLIBC_ABI_DT_RELR").unwrap();
    assert_eq!(out, b"(LIBSELINUX_1.0) (GLIBC_ABI_DT_RELR)    ");
}

pub(super) fn report(v: &View, w: &mut dyn Write) -> Result {
    let e = v.e;
    // This report is on the sections, whatever -D says. Reading them checks their links.
    let versions = e.versions().map_err(bad)?;
    let mut found = false;
    for s in &e.sections {
        let (kind, count) = match s.kind {
            VERSYM => ("symbols", s.size / 2),
            VERDEF => ("definition", s.info.into()),
            VERNEED => ("needs", s.info.into()),
            _ => continue,
        };
        found = true;
        let link = e.sections.get(s.link as usize);
        let link = link.ok_or_else(|| bad("invalid version section link"))?;
        write!(w, "\nVersion {kind} section '")?;
        w.write_all(s.name)?;
        writeln!(
            w,
            "' contains {count} {}:",
            if count == 1 { "entry" } else { "entries" }
        )?;
        write!(
            w,
            " Addr: {:#018x}  Offset: {:#010x}  Link: {} (",
            s.addr, s.offset, s.link
        )?;
        w.write_all(link.name)?;
        writeln!(w, ")")?;
        match s.kind {
            VERSYM => {
                for (i, row) in s.data.chunks(8).enumerate() {
                    write!(w, "  {:03x}:", 4 * i)?;
                    for value in row.chunks_exact(2) {
                        let raw = u16::from_le_bytes([value[0], value[1]]);
                        let index = raw & 0x7fff;
                        let name = match index {
                            0 => b"*local*".as_slice(),
                            1 => b"*global*",
                            _ => versions.lookup(raw).map_or(b"???".as_slice(), |v| v.name),
                        };
                        write!(w, "{index:4x}{}", if raw & 0x8000 == 0 { ' ' } else { 'h' })?;
                        version_name(w, name)?;
                    }
                    writeln!(w)?;
                }
            }
            VERDEF => {
                for d in &versions.definitions {
                    write!(
                        w,
                        "  {}: Rev: {}  Flags: {}  Index: {}  Cnt: {}  Name: ",
                        offset(d.offset),
                        d.revision,
                        flags(d.flags),
                        d.index,
                        1 + d.parents.len()
                    )?;
                    w.write_all(d.name)?;
                    writeln!(w)?;
                    for (i, (pos, parent)) in d.parents.iter().enumerate() {
                        write!(w, "  {}: Parent {}: ", offset(*pos), i + 1)?;
                        w.write_all(parent)?;
                        writeln!(w)?;
                    }
                }
            }
            _ => {
                for need in &versions.needs {
                    write!(
                        w,
                        "  {}: Version: {}  File: ",
                        offset(need.offset),
                        need.revision
                    )?;
                    w.write_all(need.file)?;
                    writeln!(w, "  Cnt: {}", need.requirements.len())?;
                    for req in &need.requirements {
                        write!(w, "  {}:   Name: ", offset(req.offset))?;
                        w.write_all(req.name)?;
                        writeln!(w, "  Flags: {}  Version: {}", flags(req.flags), req.index)?;
                    }
                }
            }
        }
    }
    if !found {
        writeln!(w, "\nNo version information found in {}.", v.file())?;
    }
    Ok(())
}
