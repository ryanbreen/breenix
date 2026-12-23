use super::*;

// DWARF 4 §6.1.1. GNU pubnames add a linkage and kind byte.
fn public(mut r: Reader, gnu: bool, relocated: bool, out: Out) -> Res {
    while !r.data.is_empty() {
        let (mut u, w) = r.unit()?;
        let len = u.data.len();
        let version = u.num(2)?;
        let off = u.num(w)?;
        // The public-name dump shows the in-place RELA field.
        let off = hex(if relocated { 0 } else { off });
        writeln!(out, "  Length:                              {len}")?;
        writeln!(out, "  Version:                             {version}")?;
        writeln!(out, "  Offset into .debug_info section:     {off}")?;
        writeln!(
            out,
            "  Size of area in .debug_info section: {}\n",
            u.num(w)?
        )?;
        writeln!(
            out,
            "    Offset{}",
            if gnu {
                "  Kind          Name"
            } else {
                "\tName"
            }
        )?;
        while !u.data.is_empty() {
            let off = u.num(w)?;
            if off == 0 {
                break;
            }
            write!(out, "    {off:<6x}")?;
            if gnu {
                let k = u.byte()?;
                let linkage = if k & 128 != 0 { 's' } else { 'g' };
                let kind = match (k >> 4) & 7 {
                    1 => "type",
                    2 => "variable",
                    3 => "function",
                    4 => "other",
                    _ => "no info",
                };
                write!(out, "  {linkage},{kind:<12}")?
            } else {
                write!(out, "\t")?
            }
            out.write_all(u.string()?)?;
            writeln!(out)?
        }
    }
    Ok(())
}
// DWARF 5 §6.1.2. Tuple alignment is relative to the contribution.
fn aranges(mut r: Reader, out: Out) -> Res {
    while !r.data.is_empty() {
        let start = r.pos;
        let (mut u, w) = r.unit()?;
        let len = u.data.len();
        let version = u.num(2)?;
        let off = u.num(w)?;
        let n = u.size()?;
        let segment = u.byte()? as usize;
        writeln!(out,"  Length:                   {len}\n  Version:                  {version}\n  Offset into .debug_info:  {}\n  Pointer Size:             {n}\n  Segment Size:             {segment}\n",hex(off))?;
        let stride = n * 2 + segment;
        let pad = (stride - (u.pos - start) % stride) % stride;
        u.take(pad)?;
        writeln!(
            out,
            "    Address{}Length",
            if n == 8 { "            " } else { "    " }
        )?;
        while !u.data.is_empty() {
            u.take(segment)?;
            writeln!(
                out,
                "    {:0width$x} {:0width$x}",
                u.num(n)?,
                u.num(n)?,
                width = n * 2
            )?
        }
    }
    Ok(())
}
fn strings(sec: &Section, out: Out) -> Res {
    for (i, row) in sec.data.chunks(16).enumerate() {
        write!(out, "  0x{:08x} ", sec.addr.wrapping_add((i * 16) as u64))?;
        for j in 0..16 {
            if let Some(b) = row.get(j) {
                write!(out, "{b:02x}")?
            } else {
                write!(out, "  ")?
            }
            if j % 4 == 3 {
                write!(out, " ")?
            }
        }
        for &b in row {
            write!(
                out,
                "{}",
                if (32..127).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            )?
        }
        writeln!(out)?
    }
    Ok(())
}
// DWARF 5 §7.26.
fn offsets(mut r: Reader, strs: &[u8], generic: bool, out: Out) -> Res {
    if r.data.starts_with(&[0; 4]) {
        writeln!(
            out,
            "    Length: {:#x}\n       Index   Offset [String]",
            r.data.len()
        )?;
        return offset_rows(r, 4, strs, generic, out);
    }
    while !r.data.is_empty() {
        let (mut u, w) = r.unit()?;
        writeln!(
            out,
            "    Length: {:#x}\n    Version: {:#x}\n       Index   Offset [String]",
            u.data.len(),
            u.num(2)?
        )?;
        u.num(2)?;
        offset_rows(u, w, strs, generic, out)?;
    }
    Ok(())
}
fn offset_rows(mut u: Reader, w: usize, strs: &[u8], generic: bool, out: Out) -> Res {
    let mut i = 0usize;
    while !u.data.is_empty() {
        let off = u.num(w)?;
        let off = if generic { 0 } else { off };
        write!(out, "{i:12} {off:08x}  ")?;
        out.write_all(string(strs, off)?)?;
        writeln!(out)?;
        i += 1usize
    }
    Ok(())
}
// DWARF 5 §6.3. Macro contributions are terminated by opcode zero.
fn macros(mut r: Reader, strs: &[u8], line: &[u8], legacy: bool, out: Out) -> Res {
    while !r.data.is_empty() {
        let mut w = 4;
        let mut paths = vec![];
        if !legacy {
            let pos = r.pos;
            let version = r.num(2)?;
            let flags = r.byte()?;
            if flags & 1 != 0 {
                w = 8
            }
            writeln!(out,"  Offset:                      {}\n  Version:                     {version}\n  Offset size:                 {w}",hex(pos as u64))?;
            if flags & 2 != 0 {
                let off = r.num(w)?;
                writeln!(out, "  Offset into .debug_line:     {}", hex(off))?;
                paths = line::macro_files(line, off).unwrap_or_default()
            }
            if flags & 4 != 0 {
                return Err(Bad);
            }
            writeln!(out)?
        }
        loop {
            let op = r.byte()?;
            if op == 0 {
                break;
            }
            write!(out, " DW_{}_", if legacy { "MACINFO" } else { "MACRO" })?;
            match op {
                1 | 2 | 5 | 6 => {
                    let line = r.u()?;
                    let s = if op < 3 {
                        r.string()?
                    } else {
                        string(strs, r.num(w)?)?
                    };
                    write!(
                        out,
                        "{}{} - lineno : {line} macro : ",
                        if op % 2 == 1 { "define" } else { "undef" },
                        if op < 3 { "" } else { "_strp" }
                    )?;
                    out.write_all(s)?
                }
                3 => {
                    let line = r.u()?;
                    let file = r.u()?;
                    write!(out, "start_file - lineno: {line} filenum: {file}")?;
                    if let Some(path) = paths.get(file as usize) {
                        write!(out, " filename: {path}")?
                    }
                }
                4 => write!(out, "end_file")?,
                7 => write!(out, "import - offset : {}", hex(r.num(w)?))?,
                _ => return Err(Bad),
            }
            writeln!(out)?
        }
        if !legacy && !r.data.is_empty() {
            writeln!(out)?
        }
    }
    Ok(())
}
pub(super) fn dump(obj: &Object, sec: &Section, code: u8, out: Out) -> Res {
    let mut r = Reader::new(&sec.data);
    let strs = obj.data(".debug_str", sec.name.ends_with(b".dwo"));
    match code {
        b's' => strings(sec, out)?,
        b'O' => return offsets(r, strs, obj.generic(), out),
        b'r' | b'T' => aranges(r, out)?,
        b'p' | b't' => public(
            r,
            plain(sec.name).starts_with(b".debug_gnu"),
            sec.relocated,
            out,
        )?,
        b'm' => {
            let legacy = *plain(sec.name) == *b".debug_macinfo";
            macros(r, strs, obj.data(".debug_line", false), legacy, out)?;
            if legacy {
                return Ok(());
            }
        }
        b'k' => {
            write!(out, "  Separate debug info file: ")?;
            out.write_all(r.string()?)?;
            writeln!(out)?;
            if sec.name == b".gnu_debuglink" {
                r.take((4 - r.pos % 4) % 4)?;
                writeln!(out, "  CRC value: {:#x}", r.num(4)?)?
            } else {
                writeln!(out, "  Build-ID ({} bytes):", hex(r.data.len() as u64))?;
                for b in r.data {
                    write!(out, " {b:02x}")?
                }
                writeln!(out)?
            }
        }
        _ => return Err(Bad),
    }
    writeln!(out)?;
    Ok(())
}
