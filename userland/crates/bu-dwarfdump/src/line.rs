//! DWARF 5 §6.2. Both views use the same line program.
use super::*;
#[derive(Default)]
struct File<'a> {
    name: &'a [u8],
    dir: u64,
}
fn old_table<'a>(r: &mut Reader<'a>, files: bool, out: Out) -> Res<Vec<File<'a>>> {
    let mut rows = vec![File::default()];
    let title = if files { "File Name" } else { "Directory" };
    if r.data.first() == Some(&0) {
        writeln!(out, "\n The {title} Table is empty.")?
    } else {
        writeln!(out, "\n The {title} Table (offset {:#x}):", r.pos)?;
        if files {
            writeln!(out, "  Entry\tDir\tTime\tSize\tName")?
        }
    }
    loop {
        let name = r.string()?;
        if name.is_empty() {
            break;
        }
        write!(out, "  {}\t", rows.len())?;
        let dir = if files {
            let dir = r.u()?;
            write!(out, "{dir}\t{}\t{}\t", r.u()?, r.u()?)?;
            dir
        } else {
            0
        };
        out.write_all(name)?;
        writeln!(out)?;
        rows.push(File { name, dir })
    }
    Ok(rows)
}
fn table<'a>(
    r: &mut Reader<'a>,
    w: usize,
    obj: &'a Object,
    files: bool,
    wide: bool,
    out: Out,
) -> Res<Vec<File<'a>>> {
    let title = if files { "File Name" } else { "Directory" };
    let cols = r.byte()?;
    let mut formats = Vec::new();
    for _ in 0..cols {
        formats.push((r.u()?, r.u()?))
    }
    let count = r.u()?;
    let pos = r.pos;
    if count > r.data.len() as u64 || cols == 0 && count > 0 {
        return Err(Bad);
    }
    writeln!(
        out,
        "\n The {title} Table (offset {pos:#x}, lines {count}, columns {cols}):"
    )?;
    write!(out, "  Entry")?;
    for &(c, _) in &formats {
        if c != 1 {
            write!(
                out,
                "\t{}",
                match c {
                    2 => "Dir",
                    3 => "Time",
                    4 => "Size",
                    5 => "MD5\t\t\t",
                    _ => "Unknown",
                }
            )?
        }
    }
    writeln!(out, "\tName")?;
    let mut rows = Vec::new();
    for i in 0..count {
        let mut row = File::default();
        let mut prefix = String::new();
        write!(out, "  {i}")?;
        for &(c, f) in &formats {
            if wide && c != 1 {
                write!(out, "\t({})", names::short(f))?
            }
            match f {
                8 => {
                    row.name = r.string()?;
                    if wide {
                        prefix = "(string)\t".into()
                    }
                }
                14 | 31 => {
                    let offset = r.num(w)?;
                    let offset = if obj.generic() { 0 } else { offset };
                    let line = f == 31;
                    prefix = format!(
                        "(indirect {}string, offset: {}): ",
                        if line { "line " } else { "" },
                        hex(offset)
                    );
                    if wide {
                        prefix = format!("({})\t(offset: {}): ", names::short(f), hex(offset))
                    }
                    row.name = string(
                        obj.data(
                            if line {
                                ".debug_line_str"
                            } else {
                                ".debug_str"
                            },
                            false,
                        ),
                        offset,
                    )?
                }
                30 => {
                    write!(out, " 0x")?;
                    for b in r.take(16)?.iter().rev() {
                        write!(out, "{b:02x}")?
                    }
                }
                _ => {
                    let v = match f {
                        11 => r.byte()?,
                        5 => r.num(2)?,
                        6 => r.num(4)?,
                        7 => r.num(8)?,
                        15 => r.u()?,
                        _ => return Err(Bad),
                    };
                    if c == 2 {
                        row.dir = v
                    }
                    write!(out, "\t{v}")?
                }
            }
        }
        write!(out, "\t{prefix}")?;
        out.write_all(row.name)?;
        writeln!(out)?;
        rows.push(row)
    }
    Ok(rows)
}
struct State {
    pc: u64,
    line: i64,
    file: usize,
    stmt: bool,
    view: u64,
    op: u64,
}
impl State {
    fn advance(&mut self, ops: u64, min: u64, max: u64) -> u64 {
        let n = self.op.wrapping_add(ops);
        self.op = n % max;
        let delta = (n / max).wrapping_mul(min);
        self.pc = self.pc.wrapping_add(delta);
        if delta != 0 {
            self.view = 0
        }
        delta
    }
    fn row(&self, files: &[File], end: bool, wide: bool, out: Out) -> Res {
        let name = files.get(self.file).ok_or(Bad)?.name;
        let line = if end {
            "-".into()
        } else {
            self.line.to_string()
        };
        let pad = if name.len() > 35 { 4 } else { 0 };
        let name = if !wide && name.len() > 35 {
            text(&name[name.len() - 35..]).into_owned()
        } else {
            text(name).into_owned()
        };
        write!(
            out,
            "{name:<35}{line:>width$}{:>20}",
            hex(self.pc),
            width = 9 + pad
        )?;
        if end {
            writeln!(out)?
        } else {
            let view = if self.view == 0 {
                String::new()
            } else {
                self.view.to_string()
            };
            write!(out, "{view:>8}")?;
            if self.stmt {
                write!(out, "       x")?
            }
        }
        writeln!(out)?;
        Ok(())
    }
}
pub(super) fn dump(obj: &Object, sec: &Section, decoded: bool, wide: bool, out: Out) -> Res {
    let name = text(sec.name);
    let mut r = Reader::new(&sec.data);
    if decoded {
        title(obj, out, &name)?
    } else {
        writeln!(
            out,
            "Raw dump of debug contents of section {name}{}:\n",
            obj.from()
        )?
    }
    let mut sink = io::sink();
    let (raw, rows): (Out, Out) = if decoded {
        (&mut sink, out)
    } else {
        (out, &mut sink)
    };
    while !r.data.is_empty() {
        let pos = r.pos;
        let (mut p, w) = r.unit()?;
        let length = p.data.len();
        let version = p.num(2)?;
        writeln!(raw,"  Offset:                      {}\n  Length:                      {length}\n  DWARF Version:               {version}",hex(pos as u64))?;
        if version >= 5 {
            writeln!(
                raw,
                "  Address size (bytes):        {}\n  Segment selector (bytes):    {}",
                p.size()?,
                p.byte()?
            )?
        }
        let length = p.num(w)? as usize;
        let pos = p.pos;
        let mut h = Reader {
            data: p.take(length)?,
            pos,
        };
        let min = h.byte()?;
        writeln!(
            raw,
            "  Prologue Length:             {length}\n  Minimum Instruction Length:  {min}"
        )?;
        let max = if version >= 4 {
            let v = h.byte()?;
            writeln!(raw, "  Maximum Ops per Instruction: {v}")?;
            v
        } else {
            1
        };
        let stmt = h.byte()?;
        let base = h.byte()? as i8 as i64;
        let range = h.byte()?;
        let opcode = h.byte()?;
        if max == 0 || range == 0 || opcode == 0 {
            return Err(Bad);
        }
        writeln!(raw,"  Initial value of 'is_stmt':  {stmt}\n  Line Base:                   {base}\n  Line Range:                  {range}\n  Opcode Base:                 {opcode}\n\n Opcodes:")?;
        let counts = h.take(opcode as usize - 1)?;
        for (i, n) in counts.iter().enumerate() {
            writeln!(
                raw,
                "  Opcode {} has {n} arg{}",
                i + 1,
                if *n == 1 { "" } else { "s" }
            )?
        }
        let mut parse = |files| {
            if version >= 5 {
                table(&mut h, w, obj, files, wide, raw)
            } else {
                old_table(&mut h, files, raw)
            }
        };
        let dirs = parse(false)?;
        let files = parse(true)?;
        let first = usize::from(version < 5);
        if let Some(file) = files.get(first) {
            if wide || version < 5 && dirs.len() == 1 {
                write!(rows, "CU: ")?
            }
            if wide && (version >= 5 || dirs.len() > 1) {
                if let Some(dir) = dirs.get(file.dir as usize) {
                    rows.write_all(if dir.name.is_empty() { b"." } else { dir.name })?;
                    write!(rows, "/")?
                }
            }
            rows.write_all(file.name)?;
            writeln!(rows,":\nFile name                        {}Line number    Starting address    View    Stmt",if wide{"    "}else{""})?;
        }
        if p.data.is_empty() {
            writeln!(raw, "\n No Line Number Statements.")?;
            writeln!(rows)?;
            continue;
        }
        writeln!(raw, "\n Line Number Statements:")?;
        let initial = || State {
            pc: 0,
            line: 1,
            file: 1,
            stmt: stmt != 0,
            view: 0,
            op: 0,
        };
        let mut s = initial();
        while !p.data.is_empty() {
            write!(raw, "  [{:#010x}]  ", p.pos)?;
            let op = p.byte()?;
            let mut emit = false;
            let mut end = false;
            if op >= opcode {
                let adjusted = op - opcode;
                let delta = s.advance(adjusted / range, min, max);
                let lines = base + (adjusted % range) as i64;
                s.line = s.line.wrapping_add(lines);
                write!(raw,"Special opcode {adjusted}: advance Address by {delta} to {} and Line by {lines} to {}",hex(s.pc),s.line)?;
                emit = true
            } else {
                match op {
                    0 => {
                        let mut e = Reader::new(p.block()?);
                        let code = e.byte()?;
                        write!(raw, "Extended opcode {code}: ")?;
                        match code {
                            1 => {
                                writeln!(raw, "End of Sequence")?;
                                emit = true;
                                end = true
                            }
                            2 => {
                                s.pc = e.num(e.data.len())?;
                                s.op = 0;
                                s.view = 0;
                                write!(raw, "set Address to {}", hex(s.pc))?
                            }
                            4 => write!(raw, "set Discriminator to {}", e.u()?)?,
                            _ => write!(raw, "unknown")?,
                        }
                    }
                    1 => {
                        write!(raw, "Copy")?;
                        emit = true
                    }
                    2 | 8 => {
                        let n = if op == 2 {
                            p.u()?
                        } else {
                            (255 - opcode) / range
                        };
                        let delta = s.advance(n, min, max);
                        write!(
                            raw,
                            "Advance PC by {}{delta} to {}",
                            if op == 8 { "constant " } else { "" },
                            hex(s.pc)
                        )?
                    }
                    3 => {
                        let n = p.s()?;
                        s.line = s.line.wrapping_add(n);
                        write!(raw, "Advance Line by {n} to {}", s.line)?
                    }
                    4 => {
                        s.file = p.u()? as usize;
                        write!(
                            raw,
                            "Set File Name to entry {} in the File Name Table",
                            s.file
                        )?;
                        if decoded {
                            let file = files.get(s.file).ok_or(Bad)?;
                            writeln!(rows)?;
                            if let Some(dir) = dirs.get(file.dir as usize) {
                                if !dir.name.is_empty() {
                                    rows.write_all(dir.name)?;
                                    write!(rows, "/")?
                                }
                            }
                            if version < 5 && file.dir == 0 {
                                write!(rows, "./")?
                            }
                            rows.write_all(file.name)?;
                            writeln!(
                                rows,
                                ":{}",
                                if version < 5 && file.dir == 0 {
                                    "[++]"
                                } else {
                                    ""
                                }
                            )?
                        }
                    }
                    5 => write!(raw, "Set column to {}", p.u()?)?,
                    6 => {
                        s.stmt = !s.stmt;
                        write!(raw, "Set is_stmt to {}", u8::from(s.stmt))?
                    }
                    7 => write!(raw, "Set basic block")?,
                    9 => {
                        let n = p.num(2)?;
                        s.pc = s.pc.wrapping_add(n);
                        s.op = 0;
                        s.view = 0;
                        write!(raw, "Advance PC by fixed size amount {n} to {}", hex(s.pc))?
                    }
                    10 => write!(raw, "Set prologue_end to true")?,
                    11 => write!(raw, "Set epilogue_begin to true")?,
                    12 => write!(raw, "Set ISA to {}", p.u()?)?,
                    _ => {
                        for _ in 0..counts[op as usize - 1] {
                            p.u()?;
                        }
                    }
                }
            }
            if emit {
                if !end && s.view != 0 {
                    write!(raw, " (view {})", s.view)?
                }
                if decoded {
                    s.row(&files, end, wide, rows)?
                }
                if end {
                    s = initial()
                } else {
                    s.view += 1
                }
            }
            writeln!(raw)?;
        }
        writeln!(raw)?;
        writeln!(rows)?;
    }
    Ok(())
}

pub(super) fn macro_files(data: &[u8], off: u64) -> Res<Vec<String>> {
    let (mut h, w) = Reader::at(data, off)?.unit()?;
    let version = h.num(2)?;
    if !(2..=4).contains(&version) {
        return Err(Bad);
    }
    h.num(w)?;
    h.take(if version < 4 { 4 } else { 5 })?;
    let n = h.byte()?;
    h.take(n.checked_sub(1).ok_or(Bad)? as usize)?;
    let dirs = old_table(&mut h, false, &mut io::sink())?;
    let files = old_table(&mut h, true, &mut io::sink())?;
    let mut paths = Vec::new();
    let mut budget = data.len().saturating_mul(16);
    for file in files {
        let dir = dirs.get(file.dir as usize).ok_or(Bad)?.name;
        budget = budget.checked_sub(dir.len()).ok_or(Bad)?;
        paths.push(if dir.is_empty() {
            text(file.name).into_owned()
        } else {
            format!("{}/{}", text(dir), text(file.name))
        })
    }
    Ok(paths)
}
