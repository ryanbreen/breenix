//! Shared DWARF reports for objdump and readelf.
#![forbid(unsafe_code)]
use std::borrow::Cow;
use std::io::{self, Write};
mod expr;
mod frame;
mod index;
mod info;
mod line;
mod lists;
mod names;
mod other;
#[cfg(test)]
mod tests;

pub struct Section<'a> {
    pub name: &'a [u8],
    /// Decompressed, with any object relocations applied.
    pub data: Cow<'a, [u8]>,
    pub addr: u64,
    pub relocated: bool,
}
/// The name that a section has when it is not compressed. GNU's older form of
/// compression renames .debug_info to .zdebug_info. The titles keep the file's name.
pub fn plain(name: &[u8]) -> Cow<'_, [u8]> {
    match name.strip_prefix(b".zdebug") {
        Some(rest) => [b".debug", rest].concat().into(),
        None => name.into(),
    }
}
pub struct Object<'a> {
    /// The file that the titles name, when a report covers more than one.
    pub origin: Option<&'a [u8]>,
    pub sections: Vec<Section<'a>>,
    pub machine: u16,
    pub relocatable: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Objdump,
    Readelf,
}
#[derive(Clone, Default)]
pub struct Options {
    reports: Vec<u8>,
    all_reports: bool,
    pub depth: Option<u64>,
    pub start: Option<u64>,
    pub wide: bool,
}
// Command-line vocabulary shared by both tools.
const OPTIONS: &[(u8, &str)] = &[
    (b'a', "abbrev"),
    (b'A', "addr"),
    (b'r', "aranges"),
    (b'r', "ranges"),
    (b'c', "cu_index"),
    (b'L', "decodedline"),
    (b'f', "frames"),
    (b'F', "frames-interp"),
    (b'g', "gdb_index"),
    (b'i', "info"),
    (b'o', "loc"),
    (b'm', "macro"),
    (b'p', "pubnames"),
    (b't', "pubtypes"),
    (b'R', "Ranges"),
    (b'l', "rawline"),
    (b'l', "line"),
    (b's', "str"),
    (b'O', "str-offsets"),
    (b'u', "trace_abbrev"),
    (b'T', "trace_aranges"),
    (b'U', "trace_info"),
    (b'k', "links"),
    (b'K', "follow-links"),
    (b'N', "no-follow-links"),
];
impl Options {
    fn has(&self, c: u8) -> bool {
        self.reports.contains(&c)
    }
    fn add(&mut self, c: u8) {
        if !matches!(c, b'N' | b'K') && !self.has(c) {
            self.reports.push(c)
        }
    }
    pub fn letters(&mut self, letters: &[u8]) -> Result<(), String> {
        let mut result = Ok(());
        for &c in letters {
            if OPTIONS.iter().any(|x| x.0 == c) {
                self.add(c)
            } else if result.is_ok() {
                result = Err(format!(
                    "Unrecognized debug letter option '{}'",
                    char::from(c)
                ))
            }
        }
        result
    }
    pub fn names(&mut self, mut names: &[u8]) -> Result<(), String> {
        let mut result = Ok(());
        while !names.is_empty() {
            let n = names.iter().position(|&x| x == b',').unwrap_or(names.len());
            if let Some(&(c, _)) = OPTIONS.iter().find(|x| x.1.as_bytes() == &names[..n]) {
                self.add(c)
            } else if result.is_ok() {
                result = Err(format!("Unrecognized debug option '{}'", text(names)))
            }
            names = names.get(n + 1..).unwrap_or_default();
        }
        result
    }
    pub fn all(&mut self) {
        self.all_reports = true;
        for &(c, _) in OPTIONS {
            if !matches!(c, b'L' | b'F') {
                self.add(c)
            }
        }
    }
    pub fn any(&self) -> bool {
        !self.reports.is_empty()
    }
    pub fn links(&self) -> bool {
        self.has(b'k')
    }
}

enum Error {
    Bad,
    Io(io::Error),
}
use Error::Bad;
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
type Res<T = ()> = Result<T, Error>;
type Out<'a> = &'a mut dyn Write;

#[derive(Clone, Copy)]
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn at(data: &'a [u8], pos: u64) -> Res<Self> {
        let pos = usize::try_from(pos).map_err(|_| Bad)?;
        Ok(Self {
            data: data.get(pos..).ok_or(Bad)?,
            pos,
        })
    }
    fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        let (a, b) = self.data.split_at_checked(n).ok_or(Bad)?;
        self.data = b;
        self.pos += n;
        Ok(a)
    }
    fn num(&mut self, n: usize) -> Res<u64> {
        let mut a = [0; 8];
        a.get_mut(..n).ok_or(Bad)?.copy_from_slice(self.take(n)?);
        Ok(u64::from_le_bytes(a))
    }
    fn byte(&mut self) -> Res<u64> {
        self.num(1)
    }
    fn string(&mut self) -> Res<&'a [u8]> {
        let n = self.data.iter().position(|&x| x == 0).ok_or(Bad)?;
        Ok(&self.take(n + 1)?[..n])
    }
    // DWARF 5 §7.6, including sign extension of the last group.
    fn leb(&mut self, signed: bool) -> Res<u64> {
        let mut v = 0;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            if shift == 63 && b > 1 && !(signed && b == 127) {
                return Err(Bad);
            }
            v |= (b & 127) << shift;
            if b < 128 {
                if signed && b & 64 != 0 && shift < 57 {
                    v |= u64::MAX << (shift + 7)
                }
                return Ok(v);
            }
        }
        Err(Bad)
    }
    fn u(&mut self) -> Res<u64> {
        self.leb(false)
    }
    fn s(&mut self) -> Res<i64> {
        Ok(self.leb(true)? as i64)
    }
    fn block(&mut self) -> Res<&'a [u8]> {
        let n = self.u()?;
        self.take(n as usize)
    }
    // DWARF 5 §7.4. Keep absolute offsets inside a bounded contribution.
    fn unit(&mut self) -> Res<(Self, usize)> {
        let n = self.num(4)?;
        let (n, w) = if n == u32::MAX as u64 {
            (self.num(8)?, 8)
        } else {
            (n, 4)
        };
        let pos = self.pos;
        Ok((
            Self {
                data: self.take(n as usize)?,
                pos,
            },
            w,
        ))
    }
    fn size(&mut self) -> Res<usize> {
        match self.byte()? {
            n @ 1..=8 => Ok(n as usize),
            _ => Err(Bad),
        }
    }
}
fn hex(x: u64) -> String {
    if x == 0 {
        "0".into()
    } else {
        format!("{x:#x}")
    }
}
fn text(b: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(b)
}
fn string(data: &[u8], offset: u64) -> Res<&[u8]> {
    Reader::at(data, offset)?.string()
}
fn indexed(data: &[u8], base: u64, index: u64, w: usize) -> Res<u64> {
    Reader::at(
        data,
        base.checked_add(index.checked_mul(w as u64).ok_or(Bad)?)
            .ok_or(Bad)?,
    )?
    .num(w)
}
impl Object<'_> {
    fn from(&self) -> String {
        self.origin
            .map_or_else(String::new, |file| format!(" (loaded from {})", text(file)))
    }
    /// The name and the directory of each split unit's file.
    pub fn split_units(&self) -> Vec<(String, String)> {
        let units = info::units(self, false).unwrap_or_default();
        units
            .into_iter()
            .filter(|unit| !unit.file.is_empty())
            .map(|unit| (unit.file, unit.dir))
            .collect()
    }
    // The pinned objdump uses its generic ELF backend for foreign objects.
    fn generic(&self) -> bool {
        self.machine == 0 && self.relocatable
    }
    fn data(&self, name: &str, dwo: bool) -> &[u8] {
        let name = if dwo {
            format!("{name}.dwo")
        } else {
            name.to_owned()
        };
        self.sections
            .iter()
            .find(|s| *plain(s.name) == *name.as_bytes())
            .map_or(&[], |s| &s.data)
    }
}
fn title(obj: &Object, out: Out, name: &str) -> Res {
    writeln!(out, "Contents of the {name} section{}:\n", obj.from())?;
    Ok(())
}

// The two tools load address tables at different points in the section walk.
fn load_addresses(obj: &Object, opt: &Options, tool: Tool, code: u8) -> bool {
    if code == b'o' && opt.has(b'i') {
        return true;
    }
    opt.has(b'A')
        && (tool == Tool::Readelf
            || obj
                .sections
                .iter()
                .take_while(|s| *plain(s.name) != *b".debug_info")
                .any(|s| *plain(s.name) == *b".debug_addr"))
}

fn dump(
    obj: &Object,
    opt: &Options,
    tool: Tool,
    sec: &Section,
    out: Out,
    warn: &mut dyn FnMut(&str),
) -> Res {
    let name = text(sec.name);
    let base = plain(sec.name);
    let base = text(base.strip_suffix(b".dwo").unwrap_or(&base));
    let code = match &*base {
        ".debug_info" | ".debug_types" => b'i',
        ".debug_abbrev" => b'a',
        ".debug_aranges" => b'r',
        ".debug_addr" => b'A',
        ".debug_line_str" if tool == Tool::Readelf && !opt.all_reports => return Ok(()),
        ".debug_str" | ".debug_line_str" => b's',
        ".debug_str_offsets" => b'O',
        ".debug_line" => {
            for c in [b'l', b'L'] {
                if opt.has(c) {
                    line::dump(obj, sec, c == b'L', opt.wide, out)?;
                    if c == b'L'
                        && sec.name.ends_with(b".dwo")
                        && sec.data.get(4..6) == Some(&[5, 0])
                    {
                        warn("Corrupt file name list")
                    }
                }
            }
            return Ok(());
        }
        ".debug_frame" | ".eh_frame" | ".eh_frame_hdr" if opt.has(b'F') => b'F',
        ".debug_frame" | ".eh_frame" | ".eh_frame_hdr" => b'f',
        ".debug_loc" | ".debug_loclists" => b'o',
        ".debug_ranges" | ".debug_rnglists" => b'R',
        ".debug_macro" | ".debug_macinfo" => b'm',
        ".debug_pubnames" | ".debug_gnu_pubnames" => b'p',
        ".debug_pubtypes" | ".debug_gnu_pubtypes" => b't',
        ".gnu_debuglink" | ".gnu_debugaltlink" => b'k',
        ".debug_cu_index" | ".debug_tu_index" => b'c',
        ".gdb_index" => b'g',
        ".trace_info" => b'U',
        ".trace_aranges" => b'T',
        ".trace_abbrev" => b'u',
        _ => return Ok(()),
    };
    if !(opt.has(code) || tool == Tool::Readelf && code == b'O' && opt.has(b's')) {
        return Ok(());
    }
    if code == b'c' {
        return index::package(obj, sec, out, warn);
    }
    if !matches!(code, b'i' | b'U') || opt.start.unwrap_or(0) == 0 {
        title(obj, out, &name)?;
    }
    let r = Reader::new(&sec.data);
    match code {
        b'g' => index::gdb(r, out),
        b'i' | b'U' => info::dump(obj, sec, opt, out, warn),
        b'a' | b'u' => info::abbreviations(r, out),
        b'f' | b'F' => frame::dump(obj, sec, code == b'F', out),
        b'o' | b'R' | b'A' => lists::dump(
            obj,
            sec,
            code,
            load_addresses(obj, opt, tool, code),
            out,
            warn,
        ),
        _ => other::dump(obj, sec, code, out),
    }
}
/// Name the files that hold the split units, for the links report.
pub fn links(object: &Object, out: &mut dyn Write) -> io::Result<()> {
    let units = info::units(object, false).unwrap_or_default();
    let mut first = true;
    for unit in units.iter().rev().filter(|u| !u.file.is_empty()) {
        if first {
            writeln!(
                out,
                "The .debug_info section contains link(s) to dwo file(s):\n"
            )?;
            first = false
        }
        writeln!(out, "  Name:      {}\n  Directory: {}", unit.file, unit.dir)?;
        if let Some(id) = unit.id {
            write!(out, "  ID:       ")?;
            for b in id.to_le_bytes() {
                write!(out, " {b:02x}")?
            }
        }
        writeln!(out, "\n")?
    }
    Ok(())
}
pub fn report(
    object: &Object,
    options: &Options,
    tool: Tool,
    out: &mut dyn Write,
    warn: &mut dyn FnMut(&str),
) -> io::Result<()> {
    let foreign;
    let object = if tool == Tool::Objdump && object.machine == 62 {
        foreign = Object {
            machine: 0,
            origin: object.origin,
            relocatable: object.relocatable,
            sections: object
                .sections
                .iter()
                .map(|s| Section {
                    name: s.name,
                    data: Cow::Borrowed(&s.data),
                    addr: s.addr,
                    relocated: s.relocated,
                })
                .collect(),
        };
        &foreign
    } else {
        object
    };
    for sec in &object.sections {
        if sec.data.is_empty() {
            continue;
        }
        match dump(object, options, tool, sec, out, warn) {
            Ok(()) => {}
            Err(Bad) => warn(&format!(
                "Invalid or unsupported data in {}",
                text(sec.name)
            )),
            Err(Error::Io(e)) => return Err(e),
        }
    }
    Ok(())
}
