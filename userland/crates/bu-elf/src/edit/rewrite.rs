//! Lay out the edited object. An unlinked object is packed again from the start. An
//! executable keeps its loaded bytes and program headers where they were.
use super::{
    parts::{Part, ALLOC},
    symbols::{Entry, Place},
    *,
};
use std::collections::HashMap;

pub(super) fn pair(spec: &[u8]) -> Result<(&[u8], &[u8])> {
    let i = spec
        .iter()
        .position(|x| *x == b'=')
        .ok_or_else(|| bad("expected NAME=VALUE"))?;
    if i == 0 || i + 1 == spec.len() {
        return Err(bad("empty section name or value"));
    }
    Ok((&spec[..i], &spec[i + 1..]))
}

/// What the options leave out.
pub(super) struct Mode {
    /// Every symbol that no option keeps, and the relocations that need one.
    pub all: bool,
    /// The debugging sections, and the symbols of sections and files.
    pub debug: bool,
}

impl Mode {
    fn new(args: &Args, strip: bool) -> Self {
        // `strip` with no word on what to drop drops everything.
        let implied = strip
            && ![
                "strip-debug",
                "strip-unneeded",
                "strip-symbol",
                "discard-all",
                "discard-locals",
                "only-keep-debug",
                "strip-dwo",
            ]
            .iter()
            .any(|k| args.has(k));
        let all = implied || args.has("strip-all") || args.has("strip-section-headers");
        Self {
            all,
            debug: all
                || args.has("strip-debug")
                || args.has("strip-unneeded")
                || args.has("discard-all"),
        }
    }
}

/// A string table that stores a string once, and stores none that ends another.
#[derive(Default)]
struct Strings {
    items: Vec<Vec<u8>>,
    index: HashMap<Vec<u8>, usize>,
}
impl Strings {
    fn add(&mut self, name: &[u8]) -> usize {
        if let Some(&i) = self.index.get(name) {
            return i;
        }
        self.index.insert(name.to_vec(), self.items.len());
        self.items.push(name.to_vec());
        self.items.len() - 1
    }
    /// The table, and the offset of each string.
    fn finish(self) -> Result<(Vec<u8>, Vec<u32>)> {
        // Reversed, a string that ends another sorts directly before the strings it ends.
        let mut order: Vec<usize> = (0..self.items.len()).collect();
        order.sort_by(|&a, &b| self.items[b].iter().rev().cmp(self.items[a].iter().rev()));
        let mut holder: Vec<usize> = (0..self.items.len()).collect();
        for two in order.windows(2) {
            if self.items[two[0]].ends_with(&self.items[two[1]]) {
                holder[two[1]] = holder[two[0]]
            }
        }
        let (mut table, mut offsets) = (vec![0], vec![0; self.items.len()]);
        for (i, item) in self.items.iter().enumerate() {
            if holder[i] == i && !item.is_empty() {
                offsets[i] =
                    u32::try_from(table.len()).map_err(|_| bad("string table too large"))?;
                table.extend(item);
                table.push(0);
            }
        }
        for (i, item) in self.items.iter().enumerate() {
            if holder[i] != i && !item.is_empty() {
                let whole = holder[i];
                offsets[i] = offsets[whole] + (self.items[whole].len() - item.len()) as u32;
            }
        }
        Ok((table, offsets))
    }
}

/// `-O binary`: the contents of the loaded sections, placed by load address.
fn binary(parts: &[Part], args: &Args) -> Result<Vec<u8>> {
    let mut spans: Vec<_> = parts
        .iter()
        .filter(|p| p.live() && p.flags & ALLOC != 0 && p.kind != 8 && !p.data.is_empty())
        .map(|p| (p.lma, &p.data))
        .collect();
    spans.sort_by_key(|(a, _)| *a);
    let base = spans.first().map_or(0, |(addr, _)| *addr);
    let mut bytes = Vec::new();
    let fill = args.get("gap-fill").map(number).transpose()?.unwrap_or(0) as u8;
    for (addr, data) in spans {
        let at = (addr - base) as usize;
        let end = at
            .checked_add(data.len())
            .ok_or_else(|| bad("invalid binary extent"))?;
        grow(&mut bytes, end, fill)?;
        bytes[at..end].copy_from_slice(data);
    }
    if let Some(v) = args.get("pad-to") {
        grow(&mut bytes, number(v)?.saturating_sub(base) as usize, fill)?
    }
    Ok(bytes)
}

pub(super) fn grow(data: &mut Vec<u8>, n: usize, fill: u8) -> Result<()> {
    if n > data.len() {
        if n - data.len() > 256 * 1024 * 1024 {
            return Err(bad("too many bytes to fill"));
        }
        data.try_reserve(n - data.len())
            .map_err(|_| bad("output too large"))?;
        data.resize(n, fill)
    }
    Ok(())
}

/// Pad to a section's alignment. Nothing maps these sections from the file, so eight
/// bytes are enough for any of them.
fn align(data: &mut Vec<u8>, align: u64) -> Result<u64> {
    let align = align.max(1);
    if !align.is_power_of_two() {
        return Err(bad("invalid section alignment"));
    }
    let a = align.min(8) as usize;
    let end = data
        .len()
        .checked_next_multiple_of(a)
        .ok_or_else(|| bad("alignment overflow"))?;
    grow(data, end, 0)?;
    Ok(end as u64)
}

/// Describe a flat input as a relocatable data object. It then takes the
/// same section, symbol, and serialization path as an existing ELF input.
pub(super) fn from_binary(
    input: &[u8],
    filename: &[u8],
    args: &Args,
    strip: bool,
    dest: &[u8],
) -> Result<Vec<u8>> {
    let machine: u16 = match args.get("output-target") {
        Some(b"elf64-littleaarch64") => 183,
        Some(b"elf64-x86-64") => 62,
        None | Some(b"elf64-little" | b"binary") => 0,
        Some(_) => return Err(args.report(&[dest, b": invalid bfd target"].concat())),
    };
    if let Some(arch) = args.get("binary-architecture").filter(|_| !args.flat()) {
        match (machine, arch) {
            (_, b"aarch64") | (62, b"i386:x86-64" | b"x86-64") => {}
            _ => return Err(args.report(&[b"architecture ", arch, b" unknown"].concat())),
        }
    }
    let mut header = [0; 64];
    header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    header[16] = 1;
    header[18..20].copy_from_slice(&machine.to_le_bytes());
    header[20] = 1;
    header[52] = 64;
    header[58] = 64;
    let mut default = b"_binary_".to_vec();
    default.extend(
        filename
            .iter()
            .map(|&b| if b.is_ascii_alphanumeric() { b } else { b'_' }),
    );
    let prefix = args.get("binary-symbol-prefix").unwrap_or(&default);
    let mut names = vec![0];
    let mut records = vec![0; 24];
    for (suffix, index, value) in [
        (b"_start".as_slice(), 1u16, 0),
        (b"_end", 1, input.len()),
        (b"_size", 0xfff1, input.len()),
    ] {
        let offset = names.len() as u32;
        names.extend([prefix, suffix, b"\0"].concat());
        records.extend(offset.to_le_bytes());
        records.extend([0x10, 0]);
        records.extend(index.to_le_bytes());
        records.extend((value as u64).to_le_bytes());
        records.extend(0u64.to_le_bytes());
    }
    let sections = vec![
        Section::default(),
        Section {
            name: b".data",
            kind: 1,
            flags: 3,
            align: 1,
            data: input,
            size: input.len() as u64,
            ..Default::default()
        },
        Section {
            name: b".symtab",
            kind: 2,
            link: 3,
            info: 1,
            align: 8,
            entsize: 24,
            data: &records,
            size: records.len() as u64,
            ..Default::default()
        },
        Section {
            name: b".strtab",
            kind: 3,
            align: 1,
            data: &names,
            size: names.len() as u64,
            ..Default::default()
        },
        Section {
            name: b".shstrtab",
            kind: 3,
            align: 1,
            ..Default::default()
        },
    ];
    let elf = Elf {
        bytes: &header,
        machine,
        kind: 1,
        entry: 0,
        shoff: 0,
        phoff: 0,
        shstrndx: 4,
        sections,
        programs: Vec::new(),
    };
    transform(&elf, args, strip, dest)
}

pub(super) fn transform(elf: &Elf, args: &Args, strip: bool, dest: &[u8]) -> Result<Vec<u8>> {
    if elf.shstrndx == 0 || elf.sections.len() >= 0xff00 {
        return Err(bad("missing or extended section table"));
    }
    let mode = Mode::new(args, strip);
    let (mut parts, table) = parts::load(elf)?;
    parts::select(&mut parts, args, &mode)?;
    parts::ungroup(elf, &mut parts, args, &mode)?;
    let gone: Vec<bool> = parts.iter().map(|p| p.mapped && p.gone).collect();
    parts::modify(&mut parts, args, elf.machine, dest)?;
    if args.flat() {
        return binary(&parts, args);
    }
    let related = |p: &Part| p.live() && p.rows.as_ref().is_some_and(|r| !r.rows.is_empty());
    if args.has("interleave") && parts.iter().any(related) {
        return Err(bad("relocations cannot follow interleaved bytes"));
    }
    if args.has("gap-fill") || args.has("pad-to") {
        return Err(bad("padding requires binary output"));
    }
    let entries = symbols::select(elf, table, &mut parts, args, &mode, dest)?;
    Output::number(elf, parts, entries)?.write(elf, args, &gone)
}

struct Output {
    parts: Vec<Part>,
    entries: Vec<Entry>,
    /// The output index of each part, and of its relocations.
    index: Vec<u32>,
    relocations: Vec<u32>,
    /// The output index of the static symbol table, if there is one. Its strings follow it.
    table: u32,
    /// The output index of the section names, which come last.
    names: u32,
    /// The output index of each input symbol.
    symbols: Vec<u32>,
}

impl Output {
    fn number(elf: &Elf, parts: Vec<Part>, entries: Vec<Entry>) -> Result<Self> {
        let (mut index, mut relocations) = (vec![0; parts.len()], vec![0; parts.len()]);
        let mut next = 1;
        for (i, p) in parts.iter().enumerate().filter(|(_, p)| p.live()) {
            index[i] = next;
            next += 1;
            if p.rows.is_some() {
                relocations[i] = next;
                next += 1;
            }
        }
        let mut table = 0;
        if !entries.is_empty() || relocations.iter().any(|&n| n != 0) {
            table = next;
            next += 2;
        }
        if next >= 0xff00 {
            return Err(bad("too many output sections"));
        }
        let count = entries.iter().map(|e| e.source + 1).max().unwrap_or(1);
        let mut symbols = vec![0; count];
        for (i, e) in entries.iter().enumerate().filter(|(_, e)| e.source != 0) {
            symbols[e.source] = i as u32 + 1
        }
        // A relocation section that a group lists follows its target around.
        for (i, s) in elf.sections.iter().enumerate() {
            if matches!(s.kind, 4 | 9) && s.flags & ALLOC == 0 {
                index[i] = relocations[s.info as usize]
            }
        }
        Ok(Self {
            parts,
            entries,
            index,
            relocations,
            table,
            names: next,
            symbols,
        })
    }

    fn symbol_table(&self) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut strings = Strings::default();
        let names: Vec<usize> = self.entries.iter().map(|e| strings.add(&e.name)).collect();
        let (strings, offsets) = strings.finish()?;
        let mut records = vec![0; 24];
        for (e, name) in self.entries.iter().zip(names) {
            records.extend(offsets[name].to_le_bytes());
            records.extend([e.binding << 4 | e.kind, e.other]);
            let section = match e.section {
                Place::Undefined => 0,
                Place::Reserved(n) => n,
                Place::Part(n) => self.index[n] as u16,
            };
            records.extend(section.to_le_bytes());
            records.extend(e.value.to_le_bytes());
            records.extend(e.size.to_le_bytes());
        }
        Ok((records, strings))
    }

    /// Repair the section and symbol indices that contents hold.
    fn contents(&self, p: &Part) -> Result<Vec<u8>> {
        let mut data = p.data.clone();
        match p.kind {
            // The dynamic symbols name sections too.
            11 => {
                for sym in data.chunks_exact_mut(24) {
                    let old = u16::from_le_bytes([sym[6], sym[7]]);
                    if old < 0xff00 {
                        let new = *self
                            .index
                            .get(old as usize)
                            .ok_or_else(|| bad("invalid table reference"))?;
                        sym[6..8].copy_from_slice(&(new as u16).to_le_bytes());
                    }
                }
            }
            17 if !data.is_empty() => {
                data.truncate(4);
                for member in p.data.chunks_exact(4).skip(1) {
                    let new = self.index.get(word(member) as usize);
                    let new = *new.ok_or_else(|| bad("invalid group member"))?;
                    if new != 0 {
                        data.extend(new.to_le_bytes())
                    }
                }
            }
            _ => {}
        }
        Ok(data)
    }

    fn rows(&self, p: &Part) -> Vec<u8> {
        let mut data = Vec::new();
        let Some(rows) = &p.rows else {
            return data;
        };
        for r in &rows.rows {
            data.extend(r.offset.to_le_bytes());
            data.extend(r.kind.to_le_bytes());
            data.extend(self.symbols[r.symbol as usize].to_le_bytes());
            if rows.kind == 4 {
                data.extend(r.addend.to_le_bytes())
            }
        }
        data
    }

    fn write(mut self, elf: &Elf, args: &Args, gone: &[bool]) -> Result<Vec<u8>> {
        let empty = args.has("extract-symbol");
        let mut data = if elf.programs.is_empty() {
            elf.bytes[..64].to_vec()
        } else {
            segments::image(elf, &mut self.parts, gone, args.has("only-keep-debug"))?
        };
        if empty {
            let end = (elf.phoff as usize + elf.programs.len() * 56).max(64);
            data.get_mut(end..)
                .ok_or_else(|| bad("program headers extend beyond the output"))?
                .fill(0);
        }
        let entry = match args.get("set-start") {
            Some(v) => number(v)?,
            None if empty => 0,
            None => elf.entry,
        };
        let entry = args.start.map_or(entry, |change| change.apply(entry));
        data[24..32].copy_from_slice(&entry.to_le_bytes());
        if args.output() == Some(b"elf64-little") {
            // The generic target has no machine of its own.
            data[18..20].fill(0);
        }
        if let Some(machine) = args.get("alt-machine-code") {
            let machine = number(machine)? as u16;
            data[18..20].copy_from_slice(&machine.to_le_bytes());
        }

        let headers = !args.has("strip-section-headers");
        let mut parts = std::mem::take(&mut self.parts);
        for (i, p) in parts
            .iter_mut()
            .enumerate()
            // Without headers, only what a loader reads is left to find.
            .filter(|(_, p)| p.live() && (headers || p.flags & ALLOC != 0))
        {
            if p.kind != 8 {
                p.data = self.contents(p)?;
                p.size = p.data.len() as u64;
            }
            if p.mapped {
                if p.kind != 8 && !empty {
                    let at = p.offset as usize;
                    let place = at
                        .checked_add(p.data.len())
                        .and_then(|end| data.get_mut(at..end))
                        .filter(|_| at >= 64)
                        .ok_or_else(|| bad("invalid mapped section extent"))?;
                    if elf.sections[i].size != p.size || elf.sections[i].kind == 8 {
                        return Err(bad("cannot resize a mapped section"));
                    }
                    place.copy_from_slice(&p.data);
                }
                continue;
            }
            p.offset = align(&mut data, p.align)?;
            if p.kind != 8 {
                data.extend(&p.data);
            }
        }
        self.parts = parts;
        let mut directory = vec![[0u64; 10]; self.names as usize + 1];
        let mut strings = Strings::default();
        let mut names = vec![strings.add(b""); directory.len()];
        if self.table != 0 {
            let (records, text) = self.symbol_table()?;
            let locals = self.entries.iter().filter(|e| e.binding == 0).count() as u64 + 1;
            let t = self.table as usize;
            names[t] = strings.add(b".symtab");
            names[t + 1] = strings.add(b".strtab");
            let at = align(&mut data, 8)?;
            data.extend(&records);
            directory[t] = [
                2,
                0,
                0,
                at,
                records.len() as u64,
                t as u64 + 1,
                locals,
                8,
                24,
                0,
            ];
            directory[t + 1] = [3, 0, 0, data.len() as u64, text.len() as u64, 0, 0, 1, 0, 0];
            data.extend(text);
        }
        let last = self.names as usize;
        names[last] = strings.add(b".shstrtab");
        for (i, p) in self.parts.iter().enumerate().filter(|(_, p)| p.live()) {
            let n = self.index[i] as usize;
            names[n] = strings.add(&p.name);
            let link = match p.link {
                0 => 0,
                _ if p.kind == 17 => self.table,
                old => self.index.get(old as usize).copied().unwrap_or(0),
            };
            let info = match p.kind {
                17 if p.size == 0 => 0,
                17 => self.symbols.get(p.info as usize).copied().unwrap_or(0),
                _ if p.kind != 8 && (matches!(p.kind, 4 | 9) || p.flags & 0x40 != 0) => {
                    self.index.get(p.info as usize).copied().unwrap_or(0)
                }
                _ => p.info,
            };
            directory[n] = [
                p.kind.into(),
                p.flags,
                p.addr,
                p.offset,
                p.size,
                link.into(),
                info.into(),
                p.align,
                p.entsize,
                0,
            ];
            if let (Some(name), Some(rows)) = (p.relocation_name(), &p.rows) {
                let (n, bytes) = (self.relocations[i] as usize, self.rows(p));
                names[n] = strings.add(&name);
                let at = align(&mut data, 8)?;
                data.extend(&bytes);
                let step = if rows.kind == 4 { 24 } else { 16 };
                directory[n] = [
                    rows.kind.into(),
                    0x40 | (p.flags & 0x200),
                    0,
                    at,
                    bytes.len() as u64,
                    self.table.into(),
                    self.index[i].into(),
                    8,
                    step,
                    0,
                ];
            }
        }
        if !headers {
            data[40..48].fill(0);
            data[58..64].fill(0);
            return Ok(data);
        }
        let (text, offsets) = strings.finish()?;
        directory[last] = [3, 0, 0, data.len() as u64, text.len() as u64, 0, 0, 1, 0, 0];
        data.extend(text);
        let start = align(&mut data, 8)?;
        data[40..48].copy_from_slice(&start.to_le_bytes());
        data[58..60].copy_from_slice(&64u16.to_le_bytes());
        data[60..62].copy_from_slice(&(directory.len() as u16).to_le_bytes());
        data[62..64].copy_from_slice(&(last as u16).to_le_bytes());
        for (row, name) in directory.iter().zip(names) {
            let [kind, flags, addr, offset, size, link, info, align, entsize, _] = *row;
            data.extend(offsets[name].to_le_bytes());
            data.extend((kind as u32).to_le_bytes());
            for value in [flags, addr, offset, size] {
                data.extend(value.to_le_bytes())
            }
            data.extend((link as u32).to_le_bytes());
            data.extend((info as u32).to_le_bytes());
            data.extend(align.to_le_bytes());
            data.extend(entsize.to_le_bytes());
        }
        let result = Elf::parse(&data).map_err(bad)?;
        for section in &result.sections {
            if matches!(section.kind, 2 | 11) {
                result.symbols(section).map_err(bad)?;
            }
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_string_table_survives_symbol_edit() {
        let import = Args::parse(
            "objcopy",
            ["-Ibinary", "-Oelf64-x86-64"]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap();
        let bytes = from_binary(b"data", b"asset", &import, false, b"").unwrap();
        let mut elf = Elf::parse(&bytes).unwrap();
        // Model a compiler which puts symbol and section names together.
        elf.sections[elf.shstrndx].data = elf.sections[3].data;
        elf.sections[2].link = elf.shstrndx as u32;
        let rename = Args::parse(
            "objcopy",
            ["--redefine-sym", "_binary_asset_start=first"]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap();
        let output = transform(&elf, &rename, false, b"").unwrap();
        let parsed = Elf::parse(&output).unwrap();
        let table = parsed.section(b".symtab").unwrap();
        assert_eq!(parsed.symbols(table).unwrap()[1].name, b"first");
        assert_eq!(parsed.section(b".data").unwrap().data, b"data");
    }

    #[test]
    fn large_is_a_section_flag_of_x86_64_alone() {
        // The pinned reference has no x86-64 target, so no captured case holds this.
        let flags = |target: &str| {
            let words = ["-Ibinary", target, "--set-section-flags=.data=alloc,large"];
            let args = Args::parse("objcopy", words.into_iter().map(OsString::from)).unwrap();
            let bytes = from_binary(b"data", b"asset", &args, false, b"").ok()?;
            Some(Elf::parse(&bytes).unwrap().section(b".data").unwrap().flags)
        };
        assert_eq!(flags("-Oelf64-x86-64"), Some(0x1000_0003));
        assert_eq!(flags("-Oelf64-littleaarch64"), None);
    }

    #[test]
    fn preserve_references_when_localizing_a_global() {
        let import = Args::parse(
            "objcopy",
            ["-Ibinary", "-Oelf64-x86-64"]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap();
        let bytes = from_binary(&[0; 8], b"asset", &import, false, b"").unwrap();
        let mut elf = Elf::parse(&bytes).unwrap();
        let mut rel = [0; 24];
        rel[8] = 1;
        rel[12] = 1;
        elf.sections.push(Section {
            name: b".rela.data",
            kind: 4,
            link: 2,
            info: 1,
            data: &rel,
            entsize: 24,
            ..Default::default()
        });
        elf.sections.push(Section {
            name: b".group",
            kind: 17,
            link: 2,
            info: 2,
            data: &[1, 0, 0, 0, 1, 0, 0, 0],
            entsize: 4,
            ..Default::default()
        });
        let localize = Args::parse(
            "objcopy",
            ["--localize-symbol", "_binary_asset_end"]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap();
        let output = transform(&elf, &localize, false, b"").unwrap();
        let image = Elf::parse(&output).unwrap();
        let syms = image.symbols(image.section(b".symtab").unwrap()).unwrap();
        let signature = syms[image.section(b".group").unwrap().info as usize];
        assert_eq!(signature.name, b"_binary_asset_end");
        assert_eq!(signature.bind(), 0);
        let rel = image
            .relocations(image.section(b".rela.data").unwrap())
            .unwrap();
        assert_eq!(rel[0].symbol.unwrap().name, b"_binary_asset_start");
        let remove = Args::parse(
            "strip",
            ["-N", "_binary_asset_start"]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap();
        assert!(transform(&elf, &remove, true, b"").is_err());
    }

    fn parse(words: &[&str]) -> Args {
        Args::parse("objcopy", words.iter().map(OsString::from)).unwrap()
    }

    // The reference's compressor makes other bytes, so no captured case holds these.
    #[test]
    fn compressed_debugging_sections_expand_to_the_same_bytes() {
        let words = ["-Ibinary", "-Oelf64-littleaarch64"];
        let bytes = from_binary(b"data", b"asset", &parse(&words), false, b"").unwrap();
        let text = b"the same words, the same words, the same words; ".repeat(20);
        let mut elf = Elf::parse(&bytes).unwrap();
        elf.sections.push(Section {
            name: b".debug_str",
            kind: 1,
            data: &text,
            align: 1,
            ..Default::default()
        });
        for (form, name, kind) in [
            ("zlib", b".debug_str".as_slice(), Some(1)),
            ("zlib-gabi", b".debug_str", Some(1)),
            ("zlib-gnu", b".zdebug_str", None),
            ("zstd", b".debug_str", Some(2)),
        ] {
            let args = parse(&[&format!("--compress-debug-sections={form}")]);
            let small = transform(&elf, &args, false, b"").unwrap();
            let small = Elf::parse(&small).unwrap();
            let section = small.section(name).unwrap();
            assert!(section.data.len() < text.len() / 2, "{form}");
            match kind {
                Some(kind) => assert_eq!(section.data[..4], [kind, 0, 0, 0], "{form}"),
                None => assert_eq!(section.data[..4], *b"ZLIB", "{form}"),
            }
            let args = parse(&["--decompress-debug-sections"]);
            let whole = transform(&small, &args, false, b"").unwrap();
            let whole = Elf::parse(&whole).unwrap();
            assert_eq!(whole.section(b".debug_str").unwrap().data, text, "{form}");
        }
    }

    // The pinned reference gave these names for the fixture short.o of objcopy's suite.
    #[test]
    fn a_short_compression_header_changes_only_the_name() {
        let words = ["-Ibinary", "-Oelf64-littleaarch64"];
        let bytes = from_binary(b"data", b"asset", &parse(&words), false, b"").unwrap();
        let mut elf = Elf::parse(&bytes).unwrap();
        elf.sections.push(Section {
            name: b".zdebug_str",
            kind: 1,
            data: b"ZLIB\0\0\0\0",
            align: 1,
            ..Default::default()
        });
        for (form, name) in [
            ("none", b".debug_str".as_slice()),
            ("zlib", b".debug_str"),
            ("zlib-gnu", b".zdebug_str"),
        ] {
            let args = parse(&[&format!("--compress-debug-sections={form}")]);
            let out = transform(&elf, &args, false, b"").unwrap();
            let out = Elf::parse(&out).unwrap();
            let data = out.section(name).map(|s| s.data);
            assert_eq!(data, Some(b"ZLIB\0\0\0\0".as_slice()), "{form}");
        }
    }

    // The pinned reference refuses this option.
    #[test]
    fn binary_symbols_take_a_prefix() {
        let words = ["-Ibinary", "-Oelf64-littleaarch64"];
        let args = parse(&[&words[..], &["--binary-symbol-prefix=logo"]].concat());
        let bytes = from_binary(b"data", b"asset.png", &args, false, b"").unwrap();
        let elf = Elf::parse(&bytes).unwrap();
        let symbols = elf.symbols(elf.section(b".symtab").unwrap()).unwrap();
        let names: Vec<_> = symbols.iter().map(|s| s.name).collect();
        for name in ["logo_start", "logo_end", "logo_size"] {
            assert!(names.contains(&name.as_bytes()), "{name}")
        }
    }

    #[test]
    fn strip_keeps_loaded_bytes_at_the_same_offset() {
        let import = Args::parse(
            "objcopy",
            ["-Ibinary", "-Oelf64-x86-64"]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap();
        // Reserve space before the payload for a single PT_LOAD header.
        let mut payload = vec![0; 56];
        payload.extend(b"loaded");
        let mut bytes = from_binary(&payload, b"asset", &import, false, b"").unwrap();
        let data = Elf::parse(&bytes).unwrap().shoff as usize + 64;
        bytes[16] = 2;
        bytes[32] = 64;
        bytes[54] = 56;
        bytes[56] = 1;
        bytes[64] = 1;
        bytes[68] = 6;
        bytes[72] = 120;
        bytes[96] = 6;
        bytes[104] = 6;
        bytes[data + 24] = 120;
        bytes[data + 32] = 6;
        let elf = Elf::parse(&bytes).unwrap();
        let output = transform(&elf, &Args::default(), true, b"").unwrap();
        let image = Elf::parse(&output).unwrap();
        assert!(image.section(b".symtab").is_none());
        assert_eq!(image.programs[0].data, b"loaded");
        assert_eq!(image.section(b".data").unwrap().offset, 120);
    }
}
