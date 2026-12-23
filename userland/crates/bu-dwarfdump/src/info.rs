//! DWARF 5 §7.5. Compilation units, abbreviations, and attribute forms.
use super::*;
use std::collections::BTreeMap;
struct Abbrev {
    tag: u64,
    children: bool,
    attrs: Vec<(u64, u64, u64)>,
}
fn abbrev(r: &mut Reader) -> Res<Abbrev> {
    let tag = r.u()?;
    let children = r.byte()? != 0;
    let mut attrs = Vec::new();
    loop {
        let a = r.u()?;
        let f = r.u()?;
        if a == 0 && f == 0 {
            break;
        }
        let k = if f == 33 { r.s()? as u64 } else { 0 };
        attrs.push((a, f, k))
    }
    Ok(Abbrev {
        tag,
        children,
        attrs,
    })
}
pub(super) fn abbreviations(mut r: Reader, out: Out) -> Res {
    while !r.data.is_empty() {
        writeln!(out, "  Number TAG ({})", hex(r.pos as u64))?;
        loop {
            let id = r.u()?;
            if id == 0 {
                break;
            }
            let a = abbrev(&mut r)?;
            writeln!(
                out,
                "   {id}      {}    [{} children]",
                names::tag(a.tag),
                if a.children { "has" } else { "no" }
            )?;
            for (i, f, k) in a.attrs {
                write!(out, "    {:<18} {}", names::attr(i), names::form(f))?;
                if f == 33 {
                    write!(out, ": {}", k as i64)?
                }
                writeln!(out)?
            }
            writeln!(out, "    DW_AT value: 0     DW_FORM value: 0")?;
        }
    }
    writeln!(out)?;
    Ok(())
}
#[derive(Default)]
pub(super) struct Unit {
    pub offset: u64,
    pub addr: usize,
    pub w: usize,
    pub version: u64,
    pub low: u64,
    pub addr_base: u64,
    pub indexed_pc: bool,
    loc_base: u64,
    rng_base: u64,
    pub locations: Vec<(u64, Option<u64>)>,
    pub ranges: Vec<u64>,
    strings: u64,
    dwo: bool,
    pub id: Option<u64>,
    pub file: String,
    pub dir: String,
}
impl Unit {
    fn header(&mut self, r: &mut Reader, types: bool, out: Out) -> Res<u64> {
        self.version = r.num(2)?;
        writeln!(out,"  Compilation Unit @ offset {}:\n   Length:        {:#x} ({}-bit)\n   Version:       {}",hex(self.offset),r.data.len()+2,8*self.w,self.version)?;
        let kind = if self.version >= 5 {
            let k = r.byte()?;
            self.addr = r.size()?;
            let name = match k {
                1 => "compile",
                2 => "type",
                3 => "partial",
                4 => "skeleton",
                5 => "split_compile",
                6 => "split_type",
                _ => return Err(Bad),
            };
            writeln!(out, "   Unit Type:     DW_UT_{name} ({k})")?;
            k
        } else {
            0
        };
        let ab = r.num(self.w)?;
        if kind == 0 {
            self.addr = r.size()?
        }
        writeln!(
            out,
            "   Abbrev Offset: {}\n   Pointer Size:  {}",
            hex(ab),
            self.addr
        )?;
        if matches!(kind, 4 | 5) {
            writeln!(out, "   DWO ID:        {}", hex(r.num(8)?))?
        }
        if types || matches!(kind, 2 | 6) {
            writeln!(
                out,
                "   Signature:     {}\n   Type Offset:   {}",
                hex(r.num(8)?),
                hex(r.num(self.w)?)
            )?
        }
        Ok(ab)
    }
    // Return the number or the uninterpreted bytes of a block or string.
    fn read<'a>(&self, r: &mut Reader<'a>, f: u64, k: u64) -> Res<(u64, &'a [u8])> {
        let n = match f {
            1 => self.addr,
            3 | 4 | 9 | 10 | 24 | 30 => {
                let n = match f {
                    3 => r.num(2)?,
                    4 => r.num(4)?,
                    10 => r.byte()?,
                    30 => 16,
                    _ => r.u()?,
                };
                return Ok((n, r.take(n as usize)?));
            }
            5 | 18 | 38 | 42 => 2,
            6 | 19 | 28 | 40 | 44 => 4,
            7 | 20 | 32 | 36 => 8,
            8 => return Ok((0, r.string()?)),
            11 | 12 | 17 | 37 | 41 => 1,
            13 => return Ok((r.s()? as u64, &[])),
            16 if self.version == 2 => self.addr,
            14 | 16 | 23 | 29 | 31 | 0x1f20 | 0x1f21 => self.w,
            15 | 21 | 26 | 27 | 34 | 35 | 0x1f01 | 0x1f02 => return Ok((r.u()?, &[])),
            25 => return Ok((1, &[])),
            33 => return Ok((k, &[])),
            39 | 43 => 3,
            _ => return Err(Bad),
        };
        Ok((r.num(n)?, &[]))
    }
}
// The names of the values of the attributes that DWARF 5 chapter 7 enumerates, from
// the first value of each.
const LANGUAGES: [&str; 0x40] = [
    "ANSI C",
    "non-ANSI C",
    "Ada",
    "C++",
    "Cobol 74",
    "Cobol 85",
    "FORTRAN 77",
    "Fortran 90",
    "ANSI Pascal",
    "Modula 2",
    "Java",
    "ANSI C99",
    "ADA 95",
    "Fortran 95",
    "PLI",
    "Objective C",
    "Objective C++",
    "Unified Parallel C",
    "D",
    "Python",
    "OpenCL",
    "Go",
    "Modula 3",
    "Haskell",
    "C++03",
    "C++11",
    "OCaml",
    "Rust",
    "C11",
    "Swift",
    "Julia",
    "Dylan",
    "C++14",
    "Fortran 03",
    "Fortran 08",
    "RenderScript",
    "",
    "",
    "",
    "",
    "",
    "C++17",
    "C++20",
    "C17",
    "Fortran 18",
    "Ada 2005",
    "Ada 2012",
    "Hip",
    "Assembler",
    "C Sharp",
    "Mojo",
    "GLSL",
    "GLSL_ES",
    "HLSL",
    "OpenCL C++",
    "C++ for OpenCL",
    "SYCL",
    "C++23",
    "Odin",
    "P4",
    "C23",
    "C23",
    "Fortran 23",
    "Ruby",
];
const ENCODINGS: [&str; 18] = [
    "machine address",
    "boolean",
    "complex float",
    "float",
    "signed",
    "signed char",
    "unsigned",
    "unsigned char",
    "imaginary float",
    "packed_decimal",
    "numeric_string",
    "edited",
    "signed_fixed",
    "unsigned_fixed",
    "decimal float",
    "unicode string",
    "UCS",
    "ASCII",
];
const HP_ENCODINGS: [&str; 7] = [
    "HP_float80",
    "HP_complex_float80",
    "HP_float128",
    "HP_complex_float128",
    "HP_floathpintel",
    "HP_imaginary_float80",
    "HP_imaginary_float128",
];
fn description(attribute: u64, value: u64) -> Option<Cow<'static, str>> {
    let (first, names, other): (_, &[&str], _) = match attribute {
        0x09 => (0, &["row major", "column major"], ""),
        0x13 => (1, &LANGUAGES, "unknown"),
        0x17 => (1, &["local", "exported", "qualified"], "unknown visibility"),
        0x20 => (
            0,
            &[
                "not inlined",
                "inlined",
                "declared as inline but ignored",
                "declared as inline and inlined",
            ],
            "Unknown inline attribute value",
        ),
        0x32 => (
            1,
            &["public", "protected", "private"],
            "unknown accessibility",
        ),
        0x36 => (
            1,
            &[
                "normal",
                "program",
                "nocall",
                "pass by ref",
                "pass by value",
            ],
            "unknown convention",
        ),
        0x3e if value < 0x80 => (1, &ENCODINGS, "unknown type"),
        0x3e => (0x80, &HP_ENCODINGS, "user defined type"),
        0x42 => (
            0,
            &["case_sensitive", "up_case", "down_case", "case_insensitive"],
            "unknown case",
        ),
        0x4c => (
            0,
            &["none", "virtual", "pure_virtual"],
            "unknown virtuality",
        ),
        0x5e => (
            1,
            &[
                "unsigned",
                "leading overpunch",
                "trailing overpunch",
                "leading separate",
                "trailing separate",
            ],
            "unrecognised",
        ),
        0x65 => (0, &["default", "big", "little"], "unknown endianity"),
        _ => return None,
    };
    let name = value.checked_sub(first).and_then(|i| names.get(i as usize));
    if let Some(name) = name.filter(|name| !name.is_empty()) {
        return Some((*name).into());
    }
    Some(match (attribute, value) {
        (0x09, _) => return None,
        (0x13, 0x8001) => "MIPS assembler".into(),
        (0x13, 0x8765) => "Unified Parallel C".into(),
        (0x13, 0x8000..) => format!("implementation defined: {value:#x}").into(),
        (0x13 | 0x20, _) => format!("{other}: {value:#x}").into(),
        _ => other.into(),
    })
}
// Wide reports follow type references while the forms are recognizable.
// Limit the path independently of DIE nesting, since type graphs can cycle.
struct Types<'a> {
    table: &'a BTreeMap<u64, Abbrev>,
    data: &'a [u8],
    strings: &'a [u8],
}
impl Types<'_> {
    fn names(&self, cu: &Unit, off: u64, depth: u8, out: Out) -> Res {
        if depth >= 16 {
            return Ok(());
        }
        let mut r = Reader::at(self.data, off)?;
        let Some(a) = self.table.get(&r.u()?) else {
            return Ok(());
        };
        let mut followed = false;
        for &(attr, f, k) in &a.attrs {
            if f == 33 || f == 22 {
                break;
            }
            let (v, bytes) = cu.read(&mut r, f, k)?;
            if attr == 3 && matches!(f, 8 | 14) {
                let name = if f == 8 {
                    bytes
                } else {
                    string(self.strings, v)?
                };
                write!(out, ", ")?;
                out.write_all(name)?;
            }
            if attr == 0x49 && matches!(f, 17..=21) && !followed {
                followed = true;
                self.names(cu, cu.offset.checked_add(v).ok_or(Bad)?, depth + 1, out)?
            }
        }
        Ok(())
    }
}
struct Context<'a> {
    obj: &'a Object<'a>,
    opt: &'a Options,
    machine: u16,
    warn: &'a mut dyn FnMut(&str),
    collect: bool,
}
impl Context<'_> {
    fn attr(
        &mut self,
        r: &mut Reader,
        unit: &mut Unit,
        (a, mut f, k): (u64, u64, u64),
        depth: usize,
        types: &Types,
        out: Out,
    ) -> Res {
        write!(out, "    <{:x}>   {:<18}:", r.pos, names::attr(a))?;
        while f == 22 {
            f = r.u()?;
            write!(out, " {}", names::form(f))?
        }
        let (mut v, b) = unit.read(r, f, k)?;
        // The reference leaves out the bytes of an expression that starts with an
        // indexed address.
        let bare = f == 24 && b.first() == Some(&0xa1);
        if !bare || self.opt.wide {
            write!(out, " ")?
        }
        let w = unit.w;
        let obj = self.obj;
        if obj.generic() && f == 23 {
            v = 0
        }
        if self.opt.wide {
            write!(out, "({}) ", names::short(f))?
        }
        // DWARF 5 §7.5.4. Indexed forms use the base known at this DIE.
        let loc = matches!(a, 2 | 0x40 | 0x4d) && matches!(f, 6 | 7 | 23 | 34);
        match f {
            8 | 14 | 31 | 26 | 37..=40 | 0x1f02 => {
                let s = if f == 8 {
                    b
                } else {
                    let section = if f == 31 {
                        ".debug_line_str"
                    } else {
                        ".debug_str"
                    };
                    if self.opt.wide {
                        write!(out, "(offset: {}): ", hex(v))?
                    }
                    if f == 14 || f == 31 {
                        if !self.opt.wide {
                            write!(
                                out,
                                "(indirect {}string, offset: {}): ",
                                if f == 31 { "line " } else { "" },
                                hex(v)
                            )?
                        }
                    } else {
                        if !self.opt.wide {
                            write!(out, "(indexed string: {}): ", hex(v))?
                        }
                        let idx = unit.strings.wrapping_add(v.wrapping_mul(w as u64));
                        v = if obj.generic() && idx >= 8 {
                            0
                        } else {
                            indexed(obj.data(".debug_str_offsets", unit.dwo), unit.strings, v, w)?
                        }
                    }
                    string(obj.data(section, unit.dwo), v)?
                };
                out.write_all(s)?;
                if self.collect && (a == 0x76 || a == 0x2130) {
                    unit.file = text(s).into_owned()
                } else if self.collect && a == 0x1b {
                    unit.dir = text(s).into_owned()
                }
            }
            27 | 41..=44 | 0x1f01 => {
                write!(out, "(index: {}): ", hex(v))?;
                if depth == 0 && a == 0x11 {
                    unit.indexed_pc = true;
                }
                let data = obj.data(".debug_addr", false);
                if data.is_empty() {
                    (self.warn)("Cannot fetch indexed address: the .debug_addr section is missing")
                }
                // A split unit's table starts after one header (DWARF 5 §7.27).
                let base = match unit.addr_base {
                    0 if unit.dwo && unit.version >= 5 => 2 * w as u64,
                    base => base,
                };
                v = indexed(data, base, v, unit.addr).unwrap_or(0);
                write!(out, "{}", hex(v))?
            }
            34 | 35 => {
                write!(out, "(index: {}): ", hex(v))?;
                let sec = if f == 34 {
                    ".debug_loclists"
                } else {
                    ".debug_rnglists"
                };
                if unit.dwo && obj.data(sec, false).is_empty() {
                    (self.warn)(&format!("Unable to locate {sec} section"))
                }
                let base = if w == 4 { 12 } else { 20 };
                let table = if f == 34 {
                    unit.loc_base
                } else {
                    unit.rng_base
                };
                // A split unit has an implicit offset table. In the info view,
                // the standalone tools display the result relative to zero.
                let table = if self.collect && unit.dwo && table == 0 {
                    base
                } else {
                    table
                };
                v = indexed(obj.data(sec, unit.dwo), table, v, w)?.wrapping_add(if table == 0 {
                    base
                } else {
                    table
                });
                write!(out, "{}", hex(v))?
            }
            3 | 4 | 9 | 10 | 24 | 30 => {
                if !bare {
                    write!(out, "{} byte block: ", b.len())?;
                    for byte in b {
                        write!(out, "{byte:x} ")?
                    }
                }
                if !self.collect && matches!(a,2|0x38|0x40|0x4d|0x7e|0x83..=0x86|0x2111..=0x2114) {
                    write!(out, "\t(")?;
                    expr::dump(b, unit, self.machine, out, 0)?;
                    write!(out, ")")?
                }
            }
            16 => write!(out, "<{}>", hex(v))?,
            17..=19 | 21 => write!(out, "<{}>", hex(v.wrapping_add(unit.offset)))?,
            20 => write!(out, "{}", hex(v.wrapping_add(unit.offset)))?,
            1 | 6 | 7 | 23 => write!(out, "{}", hex(v))?,
            13 | 33 => write!(out, "{}", v as i64)?,
            32 => write!(out, "signature: {}", hex(v))?,
            _ => write!(out, "{v}")?,
        }
        if self.opt.wide && a == 0x49 && matches!(f, 17..=21) {
            types.names(unit, unit.offset.checked_add(v).ok_or(Bad)?, 0, out)?
        }
        if a == 0x8c && f == 23 {
            write!(out, " (location list)")?
        }
        if loc {
            if self.collect {
                unit.locations.push((v, None));
            }
            write!(out, " (location list)")?
        }
        if let Some(desc) = description(a, v) {
            write!(out, "\t({desc})")?
        }
        match a {
            0x11 if depth == 0 => unit.low = v,
            0x55 if self.collect => unit.ranges.push(v),
            0x72 => unit.strings = v,
            0x73 | 0x2133 => unit.addr_base = v,
            0x74 => unit.rng_base = v,
            0x8c => unit.loc_base = v,
            0x2131 => unit.id = Some(v),
            0x2137 => {
                if let Some(item) = unit.locations.last_mut() {
                    item.1 = Some(if unit.dwo && unit.version >= 5 {
                        v.wrapping_add(if w == 4 { 12 } else { 20 })
                    } else {
                        v
                    })
                }
            }
            _ => (),
        }
        writeln!(out)?;
        Ok(())
    }
    fn run(&mut self, sec: &Section, out: Out) -> Res<Vec<Unit>> {
        let dwo = sec.name.ends_with(b".dwo");
        let mut r = Reader::new(&sec.data);
        let abbrevs = self.obj.data(
            if sec.name == b".trace_info" {
                ".trace_abbrev"
            } else {
                ".debug_abbrev"
            },
            dwo,
        );
        let mut units = Vec::new();
        let mut sink = io::sink();
        let start = self.opt.start.unwrap_or(0);
        let mut budget = sec
            .data
            .len()
            .saturating_mul(32)
            .saturating_add(abbrevs.len());
        while !r.data.is_empty() {
            let offset = r.pos as u64;
            let (mut body, w) = r.unit()?;
            let mut unit = Unit {
                offset,
                w,
                dwo,
                ..Unit::default()
            };
            let ab = unit.header(
                &mut body,
                plain(sec.name).starts_with(b".debug_types") || sec.name == b".trace_info",
                if start == 0 { out } else { &mut sink },
            )?;
            let mut ar = Reader::at(abbrevs, ab)?;
            let mut table = BTreeMap::new();
            loop {
                let id = ar.u()?;
                if id == 0 {
                    break;
                }
                let a = abbrev(&mut ar)?;
                budget = budget.checked_sub(a.attrs.len() + 1).ok_or(Bad)?;
                table.insert(id, a);
            }
            let types = Types {
                table: &table,
                data: &sec.data,
                strings: self.obj.data(".debug_str", dwo),
            };
            let mut depth = 0usize;
            let mut hidden = self.opt.depth == Some(0);
            let mut first = None;
            while !body.data.is_empty() {
                let pos = body.pos;
                let id = body.u()?;
                let active = pos as u64 >= start;
                if pos as u64 == start {
                    first = Some(depth)
                }
                let display = active && (depth as u64) < self.opt.depth.unwrap_or(u64::MAX);
                if display {
                    write!(out, " <{depth}><{pos:x}>: Abbrev Number: {id}")?
                } else if active && !hidden && id != 0 {
                    writeln!(out, " <{depth}><{pos:x}>: ...")?
                }
                hidden = active && !display;
                if id == 0 {
                    if display {
                        writeln!(out)?
                    }
                    depth = depth.saturating_sub(1);
                    if start > 0 && first.is_some_and(|d| depth < d) {
                        return Ok(units);
                    }
                    continue;
                }
                let a = table.get(&id).ok_or(Bad)?;
                if display {
                    writeln!(out, " ({})", names::tag(a.tag))?
                }
                // The address base can follow the first indexed PC. A link scan also
                // establishes the string base before the first DIE is displayed.
                if depth == 0 && !self.obj.generic() && unit.version >= 5 {
                    let mut copy = body;
                    for &(attr, form, k) in &a.attrs {
                        let mut f = form;
                        while f == 22 {
                            f = copy.u()?
                        }
                        let (v, _) = unit.read(&mut copy, f, k)?;
                        if attr == 0x73 {
                            unit.addr_base = v
                        }
                        if attr == 0x72 && self.opt.has(b'k') {
                            unit.strings = v
                        }
                    }
                }
                budget = budget.checked_sub(a.attrs.len()).ok_or(Bad)?;
                for &attr in &a.attrs {
                    self.attr(
                        &mut body,
                        &mut unit,
                        attr,
                        depth,
                        &types,
                        if display { out } else { &mut sink },
                    )?
                }
                if a.children {
                    depth += 1
                }
            }
            if self.collect {
                // Limit retained paths when many CUs reference the same long string.
                budget = budget
                    .checked_sub(unit.file.len())
                    .and_then(|b| b.checked_sub(unit.dir.len()))
                    .ok_or(Bad)?;
                units.push(unit)
            }
        }
        writeln!(out)?;
        Ok(units)
    }
}
pub(super) fn dump(
    obj: &Object,
    sec: &Section,
    opt: &Options,
    out: Out,
    warn: &mut dyn FnMut(&str),
) -> Res {
    Context {
        obj,
        opt,
        machine: obj.machine,
        warn,
        collect: false,
    }
    .run(sec, out)?;
    Ok(())
}
pub(super) fn units(obj: &Object, dwo: bool) -> Res<Vec<Unit>> {
    let Some(sec) = obj.sections.iter().find(|s| {
        *plain(s.name)
            == *if dwo {
                b".debug_info.dwo".as_slice()
            } else {
                b".debug_info"
            }
    }) else {
        return Ok(vec![]);
    };
    Context {
        obj,
        opt: &Options::default(),
        machine: obj.machine,
        warn: &mut |_| {},
        collect: true,
    }
    .run(sec, &mut io::sink())
}
