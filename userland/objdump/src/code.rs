//! The disassembly of -d, -D, and -S.
use crate::{
    jumps::{Art, Colors},
    names::{self, Class, Label, Labels},
    refused,
    source::Source,
    View,
};
use bu_a64::{Style, Token};
use bu_elf::{cli::*, versions::Versions};
use std::{borrow::Cow, io::Write};

/// The most memory that a section without contents may take.
const LIMIT: u64 = 1 << 30;
/// How many bytes of a data object go on one line.
const ROW: usize = 16;

/// A relocation, and the symbol that it refers to.
struct Fix {
    address: u64,
    kind: &'static str,
    name: Vec<u8>,
    addend: i64,
    /// Where an unlinked object's symbol is, or none if another file defines it.
    value: Option<u64>,
    /// The symbol has a name to show for its address.
    named: bool,
}

/// What a mapping symbol says about the bytes after it (AAELF64, "Mapping symbols").
#[derive(Clone, Copy, PartialEq)]
enum Contents {
    Code,
    Data,
}

pub struct Code<'a, 'v> {
    v: &'v View<'a, 'v>,
    labels: Labels,
    source: Option<Source<'v>>,
    all: bool,
    zeros: bool,
    raw: bool,
    prefix: bool,
    addresses: bool,
    offsets: bool,
    every: bool,
    wide: bool,
    /// Whether data is stored high byte first. Instructions never are.
    big: bool,
    /// Whether to write the relocations after each instruction.
    fixes: bool,
    width: usize,
    only: Option<&'a [u8]>,
    jumps: Option<Colors>,
    colors: Colors,
    options: bu_a64::Options,
    /// The size of the last unit, which is also how data objects are grouped.
    unit: usize,
}

/// One section's bytes and what is known about them.
struct Part<'d> {
    index: usize,
    data: &'d [u8],
    base: u64,
    /// The address digits that every line of the section leaves room for.
    digits: usize,
    fixes: Vec<Fix>,
    map: Vec<(u64, Contents)>,
}
impl Part<'_> {
    fn bytes(&self, address: u64, size: usize) -> Option<&[u8]> {
        let at = usize::try_from(address.wrapping_sub(self.base)).ok()?;
        self.data.get(at..at.checked_add(size)?)
    }
    /// The contents at an address, and the size of the unit there.
    fn contents(&self, address: u64) -> (Contents, usize) {
        let next = self.map.partition_point(|(a, _)| *a <= address);
        let kind = match next {
            0 => self.map.first().map_or(Contents::Code, |m| m.1),
            n => self.map[n - 1].1,
        };
        if kind == Contents::Code {
            return (kind, 4);
        }
        let room = self
            .map
            .get(next)
            .map_or(4, |(a, _)| a.wrapping_sub(address));
        let size = match address % 4 {
            0 if room >= 4 => 4,
            0 | 2 if room >= 2 => 2,
            _ => 1,
        };
        (kind, size)
    }
}

/// The words of all -M options, or a message for each one that is not known.
fn decoding(a: &Args) -> bu_a64::Options {
    let mut options = bu_a64::Options {
        aliases: true,
        notes: false,
    };
    let given: Vec<_> =
        a.0.options
            .iter()
            .filter(|o| o.name == "disassembler-options")
            .filter_map(|o| o.value)
            .map(|v| v.to_string_lossy())
            .collect();
    let text = given.join(",");
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let (word, tail) = rest.split_once(',').unwrap_or((rest, ""));
        match word {
            "" => {}
            "aliases" => options.aliases = true,
            "no-aliases" => options.aliases = false,
            "notes" => options.notes = true,
            "no-notes" => options.notes = false,
            _ => eprintln!("objdump: unrecognised disassembler option: {rest}"),
        }
        rest = tail;
    }
    options
}

/// How to color, by the word that an option takes.
pub fn colors(a: &Args, option: &str, word: Option<&[u8]>) -> Result<Colors> {
    Ok(match (option, word) {
        ("visualize-jumps", None) | (_, Some(b"off")) => Colors::Off,
        ("visualize-jumps", Some(b"color")) | ("disassembler-color", Some(b"on")) => Colors::Basic,
        ("visualize-jumps", Some(b"extended-color")) => Colors::Extended,
        ("disassembler-color", Some(b"extended")) => Colors::Extended,
        ("disassembler-color", Some(b"terminal")) => {
            if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                Colors::Basic
            } else {
                Colors::Off
            }
        }
        _ => return Err(refused(a, option, "unrecognized argument")),
    })
}

/// The instruction width of --insn-width, which the reference limits too.
pub fn width(a: &Args) -> Result<usize> {
    let Some(text) = a.get("insn-width") else {
        return Ok(4);
    };
    match bu_elf::debug::number(text) {
        n @ 1..=49 => Ok(n as usize),
        _ => Err(bad("error: instruction width must be in the range 1 to 49")),
    }
}

impl<'a, 'v> Code<'a, 'v> {
    pub fn new(v: &'v View<'a, 'v>, source: Option<Source<'v>>) -> Result<Self> {
        let a = v.a;
        let jumps = match a.0.options.iter().rfind(|o| o.name == "visualize-jumps") {
            None => None,
            Some(o) if o.value.is_some_and(|v| v == "off") => None,
            Some(o) => {
                let word = o.value.map(|v| v.as_encoded_bytes());
                Some(colors(a, "visualize-jumps", word)?)
            }
        };
        Ok(Self {
            v,
            labels: Labels::new(v)?,
            source,
            all: a.has("disassemble-all"),
            zeros: a.has("disassemble-zeroes"),
            raw: match a.last(&["show-raw-insn", "no-show-raw-insn"]) {
                Some(name) => name == "show-raw-insn",
                None => !a.has("prefix-addresses"),
            },
            prefix: a.has("prefix-addresses"),
            addresses: !a.has("no-addresses"),
            offsets: a.has("file-offsets"),
            every: a.has("show-all-symbols"),
            wide: a.has("wide"),
            big: match a.last(&["endian", "E"]) {
                Some(option) => a.get(option).is_some_and(|v| v == b"B" || v == b"big"),
                None => false,
            },
            fixes: a.has("reloc") || a.has("dynamic-reloc"),
            width: width(a)?,
            only: a.get("disassemble").filter(|name| !name.is_empty()),
            jumps,
            colors: match a.get("disassembler-color") {
                None => Colors::Off,
                word => colors(a, "disassembler-color", word)?,
            },
            options: decoding(a),
            unit: 1,
        })
    }

    pub fn run(&mut self, w: &mut dyn Write) -> Result {
        let v = self.v;
        if v.e.machine != 183 {
            return Err(bad("disassembly is available for AArch64 only"));
        }
        let versions = v.e.versions().map_err(bad)?;
        for (index, s) in v.e.sections.iter().enumerate() {
            let code = s.flags & 4 != 0;
            let wanted = if v.a.has("section") {
                v.selected(s.name) && (self.all || s.kind != 8)
            } else if self.all {
                s.kind != 8
            } else {
                code && s.kind != 8
            };
            if !crate::shown(s) || !wanted || s.size == 0 {
                continue;
            }
            let data = if s.kind == 8 {
                if s.size > LIMIT {
                    return Err(bad("the section is too large to disassemble"));
                }
                Cow::Owned(vec![0; s.size as usize])
            } else {
                v.contents(index)?
            };
            self.section(index, &data, &versions, w)?;
        }
        Ok(())
    }

    fn section(
        &mut self,
        index: usize,
        data: &[u8],
        versions: &Versions,
        w: &mut dyn Write,
    ) -> Result {
        let v = self.v;
        let s = &v.e.sections[index];
        let base = v.base(s);
        let end = base.saturating_add(data.len() as u64);
        let (mut at, stop) = (base.max(v.lo), end.min(v.hi));
        if at >= stop {
            return Ok(());
        }
        let digits = (stop.checked_ilog(16).unwrap_or(0) as usize + 1) / 4 * 4 + 4;
        let part = Part {
            index,
            data,
            base,
            digits,
            fixes: self.relocations(index, versions)?,
            map: self.map(index)?,
        };
        write!(w, "\nDisassembly of section ")?;
        w.write_all(s.name)?;
        writeln!(w, ":")?;
        // With --disassemble=SYMBOL, the end of what the symbol covers.
        let mut until = if self.only.is_some() { 0 } else { stop };
        while at < stop {
            let next = self
                .labels
                .of(index)
                .find(|l| l.value > at)
                .map_or(stop, |l| l.value.min(stop));
            if until <= at {
                let here = self.labels.find(v, at, index, true).and_then(|p| p.label);
                if let Some(l) = here.filter(|l| l.value == at && Some(&*l.name) == self.only) {
                    until = self.reach(l, next, stop);
                }
            }
            if at < until {
                self.chunk(&part, at, next.min(until), w)?
            }
            at = next;
        }
        Ok(())
    }

    /// Where --disassemble=SYMBOL stops: at the end of a sized function, before the
    /// function after an unsized one, and before the next symbol otherwise.
    fn reach(&self, l: &Label, next: u64, stop: u64) -> u64 {
        if l.class != Class::Function {
            return next;
        }
        if l.size > 0 {
            return l.value.saturating_add(l.size).min(stop);
        }
        self.labels
            .of(l.section)
            .find(|n| n.value > l.value && n.class == Class::Function)
            .map_or(stop, |n| n.value.min(stop))
    }

    /// The mapping symbols of a section. -D reads everything as code, and -d, when told
    /// to show a section that holds none, reads it as data.
    fn map(&self, index: usize) -> Result<Vec<(u64, Contents)>> {
        let e = self.v.e;
        if self.all {
            return Ok(vec![(0, Contents::Code)]);
        }
        if e.sections[index].flags & 4 == 0 {
            return Ok(vec![(0, Contents::Data)]);
        }
        let mut map = Vec::new();
        if let Some(table) = e.sections.iter().find(|s| s.kind == 2) {
            for s in e.symbols(table).map_err(bad)? {
                if usize::from(s.shndx) == index && s.mapping() {
                    let kind = match s.name.get(1) {
                        Some(b'd') => Contents::Data,
                        _ => Contents::Code,
                    };
                    map.push((s.value.wrapping_add(self.v.adjust), kind))
                }
            }
        }
        map.sort_by_key(|(a, _)| *a);
        Ok(map)
    }

    fn relocations(&self, index: usize, versions: &Versions) -> Result<Vec<Fix>> {
        let e = self.v.e;
        let linked = e.kind != 1;
        let mut fixes = Vec::new();
        for table in &e.sections {
            let ours = if linked {
                table.flags & 2 != 0
            } else {
                table.info as usize == index
            };
            if !matches!(table.kind, 4 | 9) || !ours {
                continue;
            }
            for r in e.relocations(table).map_err(bad)? {
                let undefined = r.symbol.as_ref().is_none_or(|s| s.shndx == 0);
                let value = r.symbol.as_ref().map_or(0, |s| s.value);
                fixes.push(Fix {
                    address: r.offset.wrapping_add(self.v.adjust),
                    kind: r.kind,
                    name: names::relocated(e, versions, &r),
                    addend: r.addend.unwrap_or(0),
                    value: (!undefined).then(|| value.wrapping_add(self.v.adjust)),
                    named: r.symbol.is_some(),
                })
            }
        }
        fixes.sort_by_key(|f| f.address);
        Ok(fixes)
    }

    /// The bytes from one symbol to the next.
    fn chunk(&mut self, part: &Part, start: u64, stop: u64, w: &mut dyn Write) -> Result {
        let v = self.v;
        let object = !self.all
            && !self.every
            && self
                .labels
                .find(v, start, part.index, true)
                .and_then(|p| p.label)
                .is_some_and(|l| l.class == Class::Object && l.value <= start);
        if !self.prefix {
            self.heading(part, start, w)?
        }
        let art = match self.jumps {
            Some(colors) if !object => Some(self.art(part, start, stop, colors)),
            _ => None,
        };
        let mut at = start;
        while at < stop {
            let rest = part
                .bytes(at, (stop - at) as usize)
                .ok_or_else(|| bad("the section is truncated"))?;
            let zeros = rest.iter().take_while(|b| **b == 0).count();
            let last = zeros == rest.len();
            if !self.zeros && (zeros >= 8 || last && zeros < 3) {
                let skip = if last { zeros } else { zeros & !3 };
                writeln!(w, "\t...")?;
                if self.fixes(part, at, at + skip as u64, w)? && self.wide {
                    writeln!(w)?
                }
                at += skip as u64;
                continue;
            }
            if let Some(source) = &mut self.source {
                source.show(v, &self.labels, part.index, at, w)?
            }
            let (kind, size) = part.contents(at);
            let size = if object { rest.len().min(ROW) } else { size };
            self.start(part, at, w)?;
            let Some(bytes) = part.bytes(at, size) else {
                writeln!(w, "Address {at:#x} is out of bounds.\n")?;
                return Ok(());
            };
            if let Some(art) = &art {
                write!(w, "{}", art.row(at))?
            }
            if object {
                self.object(bytes, w)?
            } else {
                self.unit = size;
                if self.raw {
                    self.raw(part, at, 0..size, stop, kind, w)?;
                    write!(w, "\t")?
                }
                self.unit(part, at, kind, bytes, w)?;
            }
            if self.raw && !object {
                for from in (self.width..size).step_by(self.width) {
                    writeln!(w)?;
                    self.start(part, at + from as u64, w)?;
                    self.raw(part, at, from..size, stop, kind, w)?;
                }
            }
            if !self.wide {
                writeln!(w)?
            }
            self.fixes(part, at, at + size as u64, w)?;
            if self.wide {
                writeln!(w)?
            }
            at += size as u64;
        }
        Ok(())
    }

    /// The line that names the symbol at the start of a chunk.
    fn heading(&self, part: &Part, at: u64, w: &mut dyn Write) -> Result {
        writeln!(w)?;
        let exact: Vec<_> = self
            .labels
            .of(part.index)
            .filter(|l| self.every && l.value == at)
            .collect();
        for i in 0..exact.len().max(1) {
            if self.addresses {
                write!(w, "{at:016x} ")?
            }
            match exact.get(i) {
                Some(l) => {
                    write!(w, "<")?;
                    w.write_all(&self.v.names.show(&l.name))?;
                    write!(w, ">")?;
                }
                None => self.place(part, at, false, w)?,
            }
            self.offset(part, at, w)?;
            writeln!(w, ":")?;
        }
        Ok(())
    }

    /// "<name+0x10>", in color if it is part of an instruction.
    fn place(&self, part: &Part, at: u64, ink: bool, w: &mut dyn Write) -> Result {
        let Some(p) = self.labels.find(self.v, at, part.index, !ink) else {
            return Ok(());
        };
        let ink = |style, text: &[u8], w: &mut dyn Write| {
            if ink {
                self.ink(style, text, w)
            } else {
                w.write_all(text)
            }
        };
        write!(w, "<")?;
        ink(Style::Symbol, &self.v.names.show(p.name), w)?;
        if p.offset != 0 {
            let sign: &[u8] = if p.before { b"-0x" } else { b"+0x" };
            ink(Style::Immediate, sign, w)?;
            ink(Style::Immediate, format!("{:x}", p.offset).as_bytes(), w)?;
        }
        write!(w, ">")
    }

    fn offset(&self, part: &Part, at: u64, w: &mut dyn Write) -> Result {
        if self.offsets {
            let offset = self.v.e.sections[part.index].offset;
            let offset = offset.wrapping_add(at).wrapping_sub(part.base);
            write!(w, " (File Offset: {offset:#x})")?
        }
        Ok(())
    }

    /// What goes before an instruction: its address, or its place in full.
    fn start(&self, part: &Part, at: u64, w: &mut dyn Write) -> Result {
        if !self.addresses {
            return write!(w, "\t");
        }
        if !self.prefix {
            return write!(w, "{at:width$x}:\t", width = part.digits);
        }
        write!(w, "{at:016x} ")?;
        self.place(part, at, false, w)?;
        self.offset(part, at, w)?;
        write!(w, " ")
    }

    /// The rest of an instruction's encoding, padded to the width of a line.
    fn raw(
        &self,
        part: &Part,
        at: u64,
        rest: std::ops::Range<usize>,
        stop: u64,
        kind: Contents,
        w: &mut dyn Write,
    ) -> Result {
        let width = self.width.max(self.unit);
        for j in rest.clone().take(self.width).step_by(self.unit) {
            let place = at + j as u64;
            let whole = place + self.unit as u64 <= stop;
            if let Some(bytes) = part.bytes(place, self.unit).filter(|_| whole) {
                self.hex(bytes, kind, w)?
            }
            write!(w, " ")?
        }
        for _ in (rest.end..width).step_by(self.unit) {
            field(w, b"", 2 * self.unit + 1)?
        }
        Ok(())
    }

    /// A unit as one number.
    fn hex(&self, bytes: &[u8], kind: Contents, w: &mut dyn Write) -> Result {
        let value = self.value(bytes, kind);
        write!(w, "{value:0width$x}", width = 2 * bytes.len())
    }

    fn value(&self, bytes: &[u8], kind: Contents) -> u32 {
        let join = |n, b: &u8| n << 8 | u32::from(*b);
        if self.big && kind == Contents::Data {
            bytes.iter().fold(0, join)
        } else {
            bytes.iter().rev().fold(0, join)
        }
    }

    /// A line of a data object: its bytes in units, and as text.
    fn object(&self, bytes: &[u8], w: &mut dyn Write) -> Result {
        if self.raw {
            for unit in bytes.chunks(self.unit) {
                if unit.len() == self.unit {
                    self.hex(unit, Contents::Data, w)?
                }
                write!(w, " ")?
            }
            for _ in (bytes.len()..ROW).step_by(self.unit) {
                field(w, b"", 2 * self.unit + 1)?
            }
            write!(w, "    ")?;
        }
        for &b in bytes {
            w.write_all(&[if (32..127).contains(&b) { b } else { b'.' }])?
        }
        Ok(())
    }

    fn unit(
        &self,
        part: &Part,
        at: u64,
        kind: Contents,
        bytes: &[u8],
        w: &mut dyn Write,
    ) -> Result {
        let value = self.value(bytes, kind);
        if kind == Contents::Data {
            let name = match bytes.len() {
                4 => ".word\t",
                2 => ".short\t",
                _ => ".byte\t",
            };
            self.ink(Style::SubMnemonic, name.as_bytes(), w)?;
            let text = format!("0x{value:0width$x}", width = bytes.len() * 2);
            return self.ink(Style::Immediate, text.as_bytes(), w);
        }
        let Some(inst) = bu_a64::decode(value, at, self.options) else {
            self.ink(Style::SubMnemonic, b".inst\t", w)?;
            self.ink(Style::Immediate, format!("0x{value:08x}").as_bytes(), w)?;
            return self.ink(Style::Comment, b" ; undefined", w);
        };
        for token in inst.tokens {
            match token {
                Token::Text(style, text) => self.ink(style, text.as_bytes(), w)?,
                Token::Target(target) => self.target(part, at, target, w)?,
            }
        }
        Ok(())
    }

    /// The address that an instruction refers to. In an unlinked object the relocation
    /// tells it, and the name if another file defines the symbol.
    fn target(&self, part: &Part, at: u64, target: u64, w: &mut dyn Write) -> Result {
        let (target, name) = self.resolve(part, at, target);
        if self.addresses {
            let text = if self.prefix {
                format!("{target:016x}")
            } else {
                format!("{target:x}")
            };
            self.ink(Style::Address, text.as_bytes(), w)?;
        }
        if let Some(name) = name {
            write!(w, "{}<", if self.addresses { " " } else { "" })?;
            self.ink(Style::Symbol, &self.v.names.show(name), w)?;
            write!(w, ">")?;
        } else if self
            .labels
            .find(self.v, target, part.index, false)
            .is_some()
        {
            if self.addresses {
                write!(w, " ")?
            }
            self.place(part, target, true, w)?;
            let others = self
                .labels
                .of(part.index)
                .filter(|l| self.every && l.value == target && target != 0);
            for l in others.skip(1) {
                write!(w, ",\n\t<")?;
                self.ink(Style::Symbol, &self.v.names.show(&l.name), w)?;
                write!(w, ">")?;
            }
        }
        self.offset(part, target, w)
    }

    fn resolve<'p>(&self, part: &'p Part, at: u64, target: u64) -> (u64, Option<&'p [u8]>) {
        let find = |address| {
            let i = part.fixes.partition_point(|f| f.address < address);
            part.fixes
                .get(i)
                .filter(|f| f.address == address && f.named)
        };
        if self.v.e.kind == 1 {
            match find(at) {
                Some(f) => match f.value {
                    Some(value) => (value, None),
                    None => (0, Some(&f.name)),
                },
                None => (target, None),
            }
        } else {
            // A slot that the dynamic linker fills goes by the name of its symbol.
            (target, find(target).map(|f| &*f.name))
        }
    }

    fn art(&self, part: &Part, start: u64, stop: u64, colors: Colors) -> Art {
        let mut jumps = Vec::new();
        let mut at = start;
        while at < stop {
            let (kind, size) = part.contents(at);
            let word = part.bytes(at, 4).filter(|_| kind == Contents::Code);
            if let Some(word) = word.and_then(|b| b.try_into().ok()) {
                let inst = bu_a64::decode(u32::from_le_bytes(word), at, self.options);
                if let Some(branch) = inst.and_then(|i| i.branch) {
                    let (target, name) = self.resolve(part, at, branch.target);
                    if name.is_none() && (start..stop).contains(&target) {
                        jumps.push((at, target))
                    }
                }
            }
            at += size as u64;
        }
        Art::new(jumps.into_iter(), colors)
    }

    /// The relocations of the bytes just shown. True if there are any.
    fn fixes(&self, part: &Part, from: u64, to: u64, w: &mut dyn Write) -> Result<bool> {
        let mut any = false;
        if !self.fixes {
            return Ok(any);
        }
        for f in part
            .fixes
            .iter()
            .filter(|f| (from..to).contains(&f.address))
        {
            any = true;
            write!(w, "{}", if self.wide { "\t" } else { "\t\t\t" })?;
            if self.addresses {
                write!(w, "{:x}: ", f.address)?
            }
            write!(w, "{}\t", f.kind)?;
            w.write_all(&self.v.names.show(&f.name))?;
            if f.addend != 0 {
                let sign = if f.addend < 0 { '-' } else { '+' };
                write!(w, "{sign}{:#x}", f.addend.unsigned_abs())?
            }
            if !self.wide {
                writeln!(w)?
            }
        }
        Ok(any)
    }

    fn ink(&self, style: Style, text: &[u8], w: &mut dyn Write) -> Result {
        let (basic, extended) = match style {
            Style::Text => (0, 0),
            Style::Mnemonic | Style::SubMnemonic => (33, 142),
            Style::Register => (34, 27),
            Style::Immediate | Style::Address => (35, 134),
            Style::Symbol => (32, 40),
            Style::Comment => (0, 250),
        };
        let (start, code) = match self.colors {
            Colors::Off => ("", 0),
            Colors::Basic => ("", basic),
            Colors::Extended => ("38;5;", extended),
        };
        if code == 0 {
            return w.write_all(text);
        }
        write!(w, "\x1b[{start}{code}m")?;
        w.write_all(text)?;
        write!(w, "\x1b[0m")
    }
}
