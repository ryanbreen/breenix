//! DWARF 5 §6.4 and the LSB exception handling ABI.
use super::*;
use expr::reg;
use std::collections::{BTreeMap, BTreeSet};

// LSB §10.7. Encoded pointers can be relative to their own field.
fn encoded(r: &mut Reader, enc: u64, width: usize) -> Res<u64> {
    let f = enc & 15;
    let n = match f & 7 {
        0 => width,
        1 => return r.leb(f >= 8),
        2 => 2,
        3 => 4,
        4 => 8,
        _ => return Err(Bad),
    };
    let v = r.num(n)?;
    let sh = 64 - n * 8;
    Ok(if f >= 8 {
        (((v << sh) as i64) >> sh) as u64
    } else {
        v
    })
}
fn header(sec: &Section, out: Out) -> Res {
    let mut r = Reader::new(&sec.data);
    writeln!(out, "  Version:                 {}", r.byte()?)?;
    let enc = [r.byte()?, r.byte()?, r.byte()?];
    for (label, v) in ["Pointer", "Count", "Table"].into_iter().zip(enc) {
        let ty = match v & 15 {
            0 => "absptr",
            1 => "uleb128",
            2 => "udata2",
            3 => "udata4",
            4 => "udata8",
            9 => "sleb128",
            10 => "sdata2",
            11 => "sdata4",
            12 => "sdata8",
            _ => "unknown",
        };
        let rel = match (v >> 4) & 7 {
            0 => "absolute",
            1 => "pcrel",
            2 => "textrel",
            3 => "datarel",
            4 => "funcrel",
            _ => "unknown",
        };
        writeln!(
            out,
            "  {:<25}{} ({ty}, {rel})",
            format!("{label} Encoding Format:"),
            hex(v)
        )?
    }
    let delta = encoded(&mut r, enc[0], 8)?;
    let start = if enc[0] & 112 == 16 {
        sec.addr.wrapping_add(4).wrapping_add(delta)
    } else {
        delta
    };
    let count = encoded(&mut r, enc[1], 8)?;
    writeln!(
        out,
        "  Start of frame section:  {} (offset: {})\n  Entries in search table: {}",
        hex(delta),
        hex(start),
        hex(count)
    )?;
    for _ in 0..count {
        let a = encoded(&mut r, enc[2], 8)?;
        let b = encoded(&mut r, enc[2], 8)?;
        writeln!(
            out,
            "  {} (offset: {}) -> {} fde=[{:6x}]",
            hex(a),
            hex(a.wrapping_add(sec.addr)),
            hex(b),
            b.wrapping_add(sec.addr).wrapping_sub(start)
        )?
    }
    writeln!(out)?;
    Ok(())
}
#[derive(Default, Clone)]
struct State {
    cfa: u64,
    offset: i64,
    rules: BTreeMap<u64, String>,
}
struct Cie {
    code: u64,
    data: i64,
    ra: u64,
    z: bool,
    enc: u64,
    initial: State,
    addr: usize,
    m: u16,
}
impl Cie {
    fn read(r: &mut Reader, mut addr: usize, m: u16, interp: bool, out: Out) -> Res<Self> {
        let version = r.byte()?;
        let aug = r.string()?;
        let seg = if version >= 4 {
            addr = r.size()?;
            r.byte()?
        } else {
            0
        };
        let code = r.u()?;
        let data = r.s()?;
        let ra = if version == 1 { r.byte()? } else { r.u()? };
        let z = aug.first() == Some(&b'z');
        let mut enc = 0;
        if interp {
            writeln!(out, " \"{}\" cf={code} df={data} ra={ra}", text(aug))?
        } else {
            writeln!(
                out,
                "\n  Version:               {version}\n  Augmentation:          \"{}\"",
                text(aug)
            )?;
            if version >= 4 {
                writeln!(
                    out,
                    "  Pointer Size:          {addr}\n  Segment Size:          {seg}"
                )?
            }
            writeln!(out,"  Code alignment factor: {code}\n  Data alignment factor: {data}\n  Return address column: {ra}")?;
        }
        if !z && !interp {
            writeln!(out)?
        }
        if z {
            let b = r.block()?;
            let mut a = Reader::new(b);
            for &c in aug {
                match c {
                    b'R' => enc = a.byte()?,
                    b'L' => {
                        a.byte()?;
                    }
                    b'P' => {
                        let e = a.byte()?;
                        encoded(&mut a, e, addr)?;
                    }
                    _ => (),
                }
            }
            if !interp && !b.is_empty() {
                augmentation(b, out)?
            }
        }
        Ok(Self {
            code,
            data,
            ra,
            z,
            enc,
            initial: State::default(),
            addr,
            m,
        })
    }
    fn name(&self, n: u64) -> String {
        let short = reg(self.m, n);
        let num = format!("r{n}");
        if short == num {
            num
        } else {
            format!("{num} ({short})")
        }
    }
    fn row(&self, pc: u64, s: &State, cols: &BTreeSet<u64>, out: Out) -> Res {
        let cfa = format!("{}{:+}", reg(self.m, s.cfa), s.offset);
        write!(out, "{pc:0width$x} {cfa:<9}", width = self.addr * 2)?;
        for n in cols {
            write!(out, "{:<6}", s.rules.get(n).map_or("u", String::as_str))?
        }
        writeln!(out)?;
        Ok(())
    }
    // Decode once to discover the columns, then replay only for interpreted output.
    fn run(&self, r: Reader, pc: u64, interp: bool, out: Out) -> Res<State> {
        let mut cols = self.initial.rules.keys().copied().collect::<BTreeSet<_>>();
        let mut sink = io::sink();
        let mut raw = if interp { &mut sink as Out } else { &mut *out };
        let state = self.program(r, pc, &mut cols, None, &mut raw)?;
        if interp && r.data.iter().any(|&b| b != 0) {
            write!(
                out,
                "   {:<width$}CFA      ",
                "LOC",
                width = self.addr * 2 - 2
            )?;
            for &n in &cols {
                write!(
                    out,
                    "{:<6}",
                    if n == self.ra {
                        "ra".into()
                    } else {
                        reg(self.m, n)
                    }
                )?
            }
            writeln!(out)?;
            self.program(r, pc, &mut cols, Some(out), &mut sink)?;
        }
        Ok(state)
    }
    fn program(
        &self,
        mut r: Reader,
        mut pc: u64,
        cols: &mut BTreeSet<u64>,
        mut rows: Option<Out>,
        raw: Out,
    ) -> Res<State> {
        let mut s = self.initial.clone();
        let mut stack = Vec::new();
        // DWARF 5 §7.23, with AADWARF64 return-address signing.
        while !r.data.is_empty() {
            let op = r.byte()?;
            let high = op >> 6;
            let low = op & 63;
            let tag = match high {
                1 => 2,
                2 => 5,
                3 => 6,
                _ => op,
            };
            write!(raw, "  DW_CFA_")?;
            match tag {
                0 => write!(raw, "nop")?,
                1..=4 => {
                    if let Some(out) = rows.as_deref_mut() {
                        self.row(pc, &s, cols, out)?
                    }
                    if tag == 1 {
                        pc = r.num(self.addr)?;
                        write!(raw, "set_loc: {pc:0width$x}", width = self.addr * 2)?
                    } else {
                        let (v, suffix) = if high == 1 {
                            (low, "")
                        } else {
                            let n = 1 << (tag - 2);
                            (
                                r.num(n)?,
                                match n {
                                    1 => "1",
                                    2 => "2",
                                    _ => "4",
                                },
                            )
                        };
                        let delta = v.wrapping_mul(self.code);
                        pc = pc.wrapping_add(delta);
                        write!(
                            raw,
                            "advance_loc{suffix}: {delta} to {pc:0width$x}",
                            width = self.addr * 2
                        )?
                    }
                }
                5..=9 | 17 | 20 | 21 => {
                    let n = if high == 0 { r.u()? } else { low };
                    cols.insert(n);
                    if cols.len() > 256 {
                        return Err(Bad);
                    }
                    let name = self.name(n);
                    match tag {
                        6 => {
                            write!(
                                raw,
                                "restore{}: {name}",
                                if high == 0 { "_extended" } else { "" }
                            )?;
                            s.rules.insert(
                                n,
                                self.initial
                                    .rules
                                    .get(&n)
                                    .cloned()
                                    .unwrap_or_else(|| "u".into()),
                            );
                        }
                        7 | 8 => {
                            write!(
                                raw,
                                "{}: {name}",
                                if tag == 7 { "undefined" } else { "same_value" }
                            )?;
                            s.rules.insert(n, if tag == 7 { "u" } else { "s" }.into());
                        }
                        9 => {
                            let other = r.u()?;
                            write!(raw, "register: {name} in {}", self.name(other))?;
                            s.rules.insert(n, reg(self.m, other));
                        }
                        _ => {
                            let v = if tag == 17 || tag == 21 {
                                r.s()?
                            } else {
                                r.u()? as i64
                            };
                            let offset = v.wrapping_mul(self.data);
                            let op = match tag {
                                17 => "offset_extended_sf",
                                20 => "val_offset",
                                21 => "val_offset_sf",
                                5 if high == 0 => "offset_extended",
                                _ => "offset",
                            };
                            write!(raw, "{op}: {name} at cfa{offset:+}")?;
                            s.rules.insert(
                                n,
                                format!("{}{offset:+}", if tag >= 20 { "v" } else { "c" }),
                            );
                        }
                    }
                }
                10 => {
                    if stack.len() >= 64 {
                        return Err(Bad);
                    }
                    stack.push(s.clone());
                    write!(raw, "remember_state")?
                }
                11 => {
                    s = stack.pop().ok_or(Bad)?;
                    write!(raw, "restore_state")?
                }
                12 | 18 => {
                    s.cfa = r.u()?;
                    s.offset = if tag == 12 {
                        r.u()? as i64
                    } else {
                        r.s()?.wrapping_mul(self.data)
                    };
                    write!(
                        raw,
                        "def_cfa{}: {} ofs {}",
                        if tag == 18 { "_sf" } else { "" },
                        self.name(s.cfa),
                        s.offset
                    )?
                }
                13 => {
                    s.cfa = r.u()?;
                    write!(raw, "def_cfa_register: {}", self.name(s.cfa))?
                }
                14 | 19 => {
                    s.offset = if tag == 14 {
                        r.u()? as i64
                    } else {
                        r.s()?.wrapping_mul(self.data)
                    };
                    write!(
                        raw,
                        "def_cfa_offset{}: {}",
                        if tag == 19 { "_sf" } else { "" },
                        s.offset
                    )?
                }
                45 if self.m == 183 => write!(raw, "AARCH64_negate_ra_state")?,
                46 => write!(raw, "GNU_args_size: {}", r.u()?)?,
                _ => return Err(Bad),
            }
            writeln!(raw)?;
        }
        if let Some(out) = rows {
            self.row(pc, &s, cols, out)?
        }
        Ok(s)
    }
}
fn augmentation(b: &[u8], out: Out) -> Res {
    write!(out, "  Augmentation data:    ")?;
    for v in b {
        write!(out, " {v:02x}")?
    }
    writeln!(out)?;
    Ok(())
}
pub(super) fn dump(obj: &Object, sec: &Section, interp: bool, out: Out) -> Res {
    if sec.name == b".eh_frame_hdr" {
        return header(sec, out);
    }
    let eh = sec.name == b".eh_frame";
    let mut r = Reader::new(&sec.data);
    let mut cies = BTreeMap::<u64, Cie>::new();
    let addr = if obj.machine == 0 { 4 } else { 8 };
    while !r.data.is_empty() {
        let start = r.pos as u64;
        let (mut f, w) = r.unit()?;
        let len = f.data.len();
        write!(out, "\n{start:08x} ")?;
        if len == 0 {
            writeln!(out, "ZERO terminator\n")?;
            continue;
        }
        let pos = f.pos as u64;
        let n = if eh { 4 } else { w };
        let id = f.num(n)?;
        write!(
            out,
            "{len:0width$x} {id:0digits$x} ",
            width = addr * 2,
            digits = n * 2
        )?;
        if id == if eh { 0 } else { u64::MAX >> (64 - n * 8) } {
            write!(out, "CIE")?;
            let mut cie = Cie::read(&mut f, addr, obj.machine, interp, out)?;
            cie.initial = cie.run(f, 0, interp, out)?;
            cies.insert(start, cie);
        } else {
            let offset = if eh {
                pos.checked_sub(id).ok_or(Bad)?
            } else {
                id
            };
            let cie = cies.get(&offset).ok_or(Bad)?;
            let base = if cie.enc & 112 == 16 {
                sec.addr.wrapping_add(f.pos as u64)
            } else {
                0
            };
            let value = encoded(&mut f, cie.enc, cie.addr)?;
            let pc = if obj.generic() && sec.relocated {
                base
            } else {
                base.wrapping_add(value)
            };
            let end = pc.wrapping_add(encoded(&mut f, cie.enc, cie.addr)?);
            writeln!(
                out,
                "FDE cie={offset:08x} pc={pc:0width$x}..{end:0width$x}",
                width = cie.addr * 2
            )?;
            if cie.z {
                let aug = f.block()?;
                if !interp && !aug.is_empty() {
                    augmentation(aug, out)?
                }
            }
            cie.run(f, pc, interp, out)?;
        }
    }
    writeln!(out)?;
    Ok(())
}
