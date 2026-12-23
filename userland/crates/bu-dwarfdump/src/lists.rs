//! DWARF 5 §2.6, §7.27, §7.28, and §7.29.
use super::*;
use info::Unit;
const LOC: &str = "    Offset   Begin            End              Expression";
const RANGE: &str = "    Offset   Begin    End";
fn addresses(mut r: Reader, units: &[Unit], out: Out, warn: &mut dyn FnMut(&str)) -> Res {
    for cu in units {
        let start = r.pos;
        writeln!(
            out,
            "  For compilation unit at offset {}:\n\tIndex\tAddress",
            hex(cu.offset)
        )?;
        if cu.version < 5 {
            let mut i = 0usize;
            while !r.data.is_empty() {
                writeln!(
                    out,
                    "\t{i}:\t{:0width$x}",
                    r.num(cu.addr)?,
                    width = 2 * cu.addr
                )?;
                i += 1
            }
            break;
        }
        let (mut u, _) = r.unit()?;
        u.num(2)?;
        let n = u.size()?;
        u.byte()?;
        let header = cu.addr_base.saturating_sub(start as u64);
        if !matches!(header, 8 | 16) {
            warn(&format!("Corrupt .debug_addr section: expecting header size of 8 or 16, but found {header} instead"));
            continue;
        }
        let mut i = 0usize;
        while !u.data.is_empty() {
            writeln!(out, "\t{i}:\t{:0width$x}", u.num(n)?, width = n * 2)?;
            i += 1
        }
    }
    Ok(())
}
fn header<'a>(r: &mut Reader<'a>, loc: bool, out: Out) -> Res<(Reader<'a>, usize)> {
    let pos = hex(r.pos as u64);
    let (mut u, w) = r.unit()?;
    if loc {
        writeln!(out, "Table at Offset {pos}")?
    } else {
        writeln!(out, " Table at Offset: {pos}:")?
    }
    let len = u.data.len();
    let v = u.num(2)?;
    let n = u.size()?;
    let seg = u.byte()?;
    let count = u.num(4)?;
    writeln!(out,"  Length:          {}\n  DWARF version:   {v}\n  Address size:    {n}\n  Segment size:    {seg}\n  Offset entries:  {count}",hex(len as u64))?;
    if count > 0 {
        writeln!(
            out,
            "\n   Offset Entries starting at {}:",
            hex(u.pos as u64)
        )?;
        for i in 0..count {
            writeln!(out, "    [{i:6}] {}", hex(u.num(w)?))?
        }
    }
    Ok((u, n))
}
fn ordering(a: u64, b: u64) -> &'static str {
    match a.cmp(&b) {
        std::cmp::Ordering::Equal => " (start == end)",
        std::cmp::Ordering::Greater => " (start > end)",
        std::cmp::Ordering::Less => "",
    }
}
fn ranges(
    mut r: Reader,
    modern: bool,
    units: &[Unit],
    addr: &[u8],
    out: Out,
    warn: &mut dyn FnMut(&str),
) -> Res {
    writeln!(out)?;
    if !modern {
        writeln!(out, "{RANGE}")?;
        let mut lists = units
            .iter()
            .flat_map(|cu| cu.ranges.iter().map(move |&off| (off, cu)))
            .collect::<Vec<_>>();
        lists.sort_by_key(|x| x.0);
        lists.dedup_by_key(|x| x.0);
        for (off, cu) in lists {
            if off < r.pos as u64 {
                continue;
            }
            r.take(off as usize - r.pos)?;
            let mut base = cu.low;
            let n = cu.addr;
            loop {
                let a = r.num(n)?;
                let b = r.num(n)?;
                write!(out, "    {off:08x} ")?;
                if a == 0 && b == 0 {
                    writeln!(out, "<End of list>")?;
                    break;
                }
                if a == u64::MAX >> (64 - n * 8) {
                    base = b;
                    writeln!(out, "{a:016x} {b:016x} (base address)")?
                } else {
                    writeln!(
                        out,
                        "{:016x} {:016x}{}",
                        a.wrapping_add(base),
                        b.wrapping_add(base),
                        ordering(a, b)
                    )?
                }
            }
        }
        return Ok(());
    }
    while !r.data.is_empty() {
        let (mut p, n) = header(&mut r, false, out)?;
        writeln!(out, "{RANGE}")?;
        let cu = units.iter().find(|u| {
            u.ranges
                .iter()
                .any(|&v| v >= p.pos as u64 && v < r.pos as u64)
        });
        let mut base = cu.map_or(0, |u| u.low);
        let addr_base = cu.or_else(|| units.first()).map_or(0, |u| u.addr_base);
        let mut lookup = |index| {
            indexed(addr, addr_base, index, n).unwrap_or_else(|_| {
                warn("Cannot fetch indexed address: the .debug_addr section is missing");
                0
            })
        };
        while !p.data.is_empty() {
            write!(out, "    {:08x} ", p.pos)?;
            let op = p.byte()?;
            let (a, b) = match op {
                0 => {
                    writeln!(out, "<End of list>")?;
                    continue;
                }
                1 | 5 => {
                    base = if op == 1 { lookup(p.u()?) } else { p.num(n)? };
                    writeln!(out, "{base:016x} (base address)")?;
                    continue;
                }
                2 => (lookup(p.u()?), lookup(p.u()?)),
                3 => {
                    let a = lookup(p.u()?);
                    (a, a.wrapping_add(p.u()?))
                }
                4 => (base.wrapping_add(p.u()?), base.wrapping_add(p.u()?)),
                6 => (p.num(n)?, p.num(n)?),
                7 => {
                    let a = p.num(n)?;
                    (a, a.wrapping_add(p.u()?))
                }
                _ => return Err(Bad),
            };
            writeln!(out, "{a:016x} {b:016x} {}", ordering(a, b))?;
        }
    }
    Ok(())
}
fn location(
    r: &mut Reader,
    cu: &Unit,
    modern: bool,
    views: Option<u64>,
    off: u64,
    obj: &Object,
    out: Out,
) -> Res {
    let n = cu.addr;
    let lookup = |i| indexed(obj.data(".debug_addr", false), cu.addr_base, i, n);
    let mut base = cu.low;
    let mut pairs = Vec::new();
    if let Some(v) = views {
        if v < r.pos as u64 {
            return Err(Bad);
        }
        r.take(v as usize - r.pos)?;
        writeln!(out)?;
        while (r.pos as u64) < off {
            let pos = r.pos;
            let a = r.u()?;
            let b = r.u()?;
            writeln!(out, "    {pos:08x} v{a:015x} v{b:015x} location view pair")?;
            pairs.push((pos, a, b))
        }
        writeln!(out)?;
    }
    r.take((off as usize).checked_sub(r.pos).ok_or(Bad)?)?;
    let mut pairs = pairs.into_iter();
    loop {
        write!(out, "    {:08x} ", r.pos)?;
        let (a, b) = if modern {
            match r.byte()? {
                0 => break,
                1 => {
                    base = lookup(r.u()?)?;
                    writeln!(out, "{base:016x} (base address)")?;
                    continue;
                }
                2 => (lookup(r.u()?)?, lookup(r.u()?)?),
                3 => {
                    let a = lookup(r.u()?)?;
                    (a, a.wrapping_add(r.u()?))
                }
                4 => (base.wrapping_add(r.u()?), base.wrapping_add(r.u()?)),
                5 => (0, u64::MAX),
                6 => {
                    base = r.num(n)?;
                    writeln!(out, "{base:016x} (base address)")?;
                    continue;
                }
                7 => (r.num(n)?, r.num(n)?),
                8 => {
                    let a = r.num(n)?;
                    (a, a.wrapping_add(r.u()?))
                }
                _ => return Err(Bad),
            }
        } else {
            let a = r.num(n)?;
            let b = r.num(n)?;
            // A view can have a nonempty lifetime at a single relocated PC.
            if a == 0 && b == 0 && pairs.len() == 0 {
                break;
            }
            if a == u64::MAX >> (64 - 8 * n) {
                base = b;
                writeln!(out, "{a:016x} {b:016x} (base address)")?;
                continue;
            }
            (base.wrapping_add(a), base.wrapping_add(b))
        };
        if let Some((pos, x, y)) = pairs.next() {
            write!(
                out,
                "v{x:015x} v{y:015x} views at {pos:08x} for:\n             "
            )?
        }
        write!(out, "{a:016x} {b:016x} (")?;
        let len = if modern { r.u()? } else { r.num(2)? };
        expr::dump(r.take(len as usize)?, cu, obj.machine, out, 0)?;
        writeln!(out, ")")?
    }
    writeln!(out, "<End of list>")?;
    Ok(())
}
pub(super) fn dump(
    obj: &Object,
    sec: &Section,
    code: u8,
    load_addr: bool,
    out: Out,
    warn: &mut dyn FnMut(&str),
) -> Res {
    let dwo = sec.name.ends_with(b".dwo");
    let units = info::units(obj, dwo)?;
    let mut r = Reader::new(&sec.data);
    let modern = text(sec.name).contains("lists");
    match code {
        b'A' => addresses(r, &units, out, warn)?,
        b'R' => ranges(
            r,
            modern,
            &units,
            if load_addr {
                obj.data(".debug_addr", false)
            } else {
                &[]
            },
            out,
            warn,
        )?,
        _ => {
            if !load_addr {
                for _ in units.iter().filter(|cu| cu.indexed_pc) {
                    warn("Cannot fetch indexed address: the .debug_addr section is missing");
                }
            }
            if !modern {
                if sec.relocated && units.first().is_some_and(|u| u.version == 2) {
                    writeln!(out," Warning: This section has relocations - addresses seen here may not be accurate.\n")?
                }
                writeln!(out, "{LOC}")?
            }
            let mut entries = units
                .iter()
                .flat_map(|cu| cu.locations.iter().map(move |&(off, v)| (off, v, cu)))
                .collect::<Vec<_>>();
            entries.sort_by_key(|x| x.0);
            entries.dedup_by_key(|x| x.0);
            let mut items = entries.into_iter().peekable();
            while !r.data.is_empty() {
                let mut p = if modern {
                    let (p, _) = header(&mut r, true, out)?;
                    // With no skeleton, the offset table is the last part
                    // we can resolve. Never interpret its end as another unit.
                    if dwo && obj.data(".debug_addr", false).is_empty() {
                        continue;
                    }
                    writeln!(out, "\n{LOC}")?;
                    p
                } else {
                    let p = r;
                    r.take(r.data.len())?;
                    p
                };
                while let Some(&(off, v, cu)) = items.peek() {
                    if off >= r.pos as u64 {
                        break;
                    }
                    items.next();
                    if off < p.pos as u64 {
                        continue;
                    }
                    location(&mut p, cu, modern, v, off, obj, out)?
                }
            }
        }
    }
    writeln!(out)?;
    Ok(())
}
