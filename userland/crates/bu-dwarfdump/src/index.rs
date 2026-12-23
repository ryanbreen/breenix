//! Package indexes and the GDB accelerator table.
use super::*;

// DWARF package format §7.3.5. Version 2 numbers differ from DWARF 5.
pub(super) fn package(obj: &Object, sec: &Section, out: Out, warn: &mut dyn FnMut(&str)) -> Res {
    let mut r = Reader::new(&sec.data);
    if r.data.len() <= 16 {
        warn(&format!(
            "Section {} is too small to contain a CU/TU header",
            text(sec.name)
        ));
        return Ok(());
    }
    title(obj, out, &text(sec.name))?;
    let version = r.num(4)?;
    let cols = r.num(4)? as usize;
    let rows = r.num(4)? as usize;
    let slots = r.num(4)? as usize;
    writeln!(out,"  Version:                 {version}\n  Number of columns:       {cols}\n  Number of used entries:  {rows}\n  Number of slots:         {slots}\n")?;
    if version != 2 {
        writeln!(out, "  Unsupported version ({version})\n")?;
        return Ok(());
    }
    let hashes = r.take(slots.checked_mul(8).ok_or(Bad)?)?;
    let indices = r.take(slots.checked_mul(4).ok_or(Bad)?)?;
    let stride = cols.checked_mul(4).ok_or(Bad)?;
    let ids = r.take(stride)?;
    let mut names = Reader::new(ids);
    let mut columns = String::new();
    while !names.data.is_empty() {
        let id = names.num(4)?;
        let name = match id {
            1 => "info",
            2 => "types",
            3 => "abbrev",
            4 => "line",
            5 => "loc",
            6 => "str_off",
            7 => "macinfo",
            8 => "macro",
            _ => "unknown",
        };
        columns.push_str(&format!("{name:>9}"));
    }
    for label in ["Offset", "Size"] {
        let data = r.take(stride.checked_mul(rows).ok_or(Bad)?)?;
        writeln!(out, "  {label} table\n  slot  dwo_id            {columns}")?;
        let mut hashes = Reader::new(hashes);
        let mut indices = Reader::new(indices);
        let mut seen = std::collections::BTreeSet::new();
        for slot in 0..slots {
            let hash = hashes.num(8)?;
            let idx = indices.num(4)? as usize;
            if idx == 0 {
                continue;
            }
            if idx > rows || !seen.insert(idx) {
                return Err(Bad);
            }
            let mut row = Reader::at(data, ((idx - 1) * stride) as u64)?;
            write!(out, "  [{slot:3}] {}", hex(hash))?;
            for _ in 0..cols {
                write!(out, "{:9}", row.num(4)?)?
            }
            writeln!(out)?
        }
        writeln!(out)?
    }
    Ok(())
}

// GDB index format, versions 7 and 8. The constant pool holds both
// NUL-terminated names and vectors of packed CU references.
pub(super) fn gdb(mut r: Reader, out: Out) -> Res {
    let version = r.num(4)?;
    writeln!(out, "Version {version}\n")?;
    let mut offsets = [0; 5];
    for v in &mut offsets {
        *v = r.num(4)? as usize
    }
    if offsets[0] < r.pos {
        return Err(Bad);
    }
    r.take(offsets[0] - r.pos)?;
    let mut parts = Vec::new();
    for pair in offsets.windows(2) {
        parts.push(Reader::new(
            r.take(pair[1].checked_sub(pair[0]).ok_or(Bad)?)?,
        ))
    }
    let pool = r.data;
    let mut cu = parts[0];
    let mut tu = parts[1];
    let mut addr = parts[2];
    let mut symbols = parts[3];
    writeln!(out, "CU table:")?;
    let mut count = 0usize;
    while !cu.data.is_empty() {
        let start = cu.num(8)?;
        let end = start.wrapping_add(cu.num(8)?).wrapping_sub(1);
        writeln!(out, "[{count:3}] {} - {}", hex(start), hex(end))?;
        count += 1
    }
    writeln!(out, "\nTU table:")?;
    while !tu.data.is_empty() {
        writeln!(
            out,
            "[{:3}] {} {} {:016x}",
            tu.pos / 24,
            hex(tu.num(8)?),
            hex(tu.num(8)?),
            tu.num(8)?
        )?
    }
    writeln!(out, "\nAddress table:")?;
    while !addr.data.is_empty() {
        writeln!(
            out,
            "{:016x} {:016x} {}",
            addr.num(8)?,
            addr.num(8)?,
            addr.num(4)?
        )?
    }
    writeln!(out, "\nSymbol table:")?;
    let mut budget = pool.len().saturating_mul(8);
    while !symbols.data.is_empty() {
        let i = symbols.pos / 8;
        let name = symbols.num(4)?;
        let vector = symbols.num(4)?;
        if name == 0 && vector == 0 {
            continue;
        }
        let mut entries = Reader::at(pool, vector)?;
        let n = entries.num(4)?;
        budget = budget.checked_sub(n as usize).ok_or(Bad)?;
        write!(out, "[{i:3}] ")?;
        out.write_all(string(pool, name)?)?;
        write!(out, ":")?;
        for _ in 0..n {
            let v = entries.num(4)?;
            let idx = v & 0xffffff;
            write!(out, "{}{}", if n > 1 { "\n\t" } else { " " }, idx)?;
            let scope = if v >> 31 == 0 { "global" } else { "static" };
            let kind = match (v >> 28) & 7 {
                1 => "type",
                2 => "variable",
                3 => "function",
                4 => "other",
                _ => "unknown",
            };
            if version >= 7 {
                write!(out, " [{scope}, {kind}]")?
            }
        }
        writeln!(out)?
    }
    Ok(())
}
