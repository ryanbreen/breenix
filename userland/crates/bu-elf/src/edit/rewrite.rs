//! Rebuild the section directory and repair all section and symbol indices.
//! Keep the original program header table and loadable bytes at fixed offsets.
use super::*;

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

struct Output<'a> {
    src: usize,
    section: Section<'a>,
    name: Vec<u8>,
    content: Vec<u8>,
}

fn insert(table: &mut Vec<u8>, name: &[u8]) -> Result<u32> {
    if name.is_empty() {
        return Ok(0);
    }
    let index = u32::try_from(table.len()).map_err(|_| bad("string table too large"))?;
    table.extend(name);
    table.push(0);
    Ok(index)
}

fn map_lookup(map: &[u32], i: u32) -> Result<u32> {
    map.get(i as usize)
        .copied()
        .ok_or_else(|| bad("invalid table reference"))
}

fn symbol_ref(sections: &[u32], old: u16) -> Result<u16> {
    if old >= 0xff00 {
        return Ok(old);
    }
    Ok(map_lookup(sections, old.into())? as u16)
}

// Old symbol numbers occur in relocation records and group signatures.
// Reorder locals before globals, then apply the same permutation everywhere.
fn symbols(
    elf: &Elf,
    args: &Args,
    all: bool,
    map: &[u32],
    out: &mut [Output],
    table: usize,
) -> Result<()> {
    let src = out[table].src;
    let old = &elf.sections[src];
    let names = if old.link as usize == elf.shstrndx && out[table].section.link == 0 {
        // The input shares a string table. The new symbol names have
        // their own section directly after the static symbol table.
        table + 1
    } else {
        map_lookup(map, old.link)? as usize
    };
    if names == 0 || out[names].section.kind != 3 || out[names].section.flags & 2 != 0 {
        return Err(bad("missing symbol names"));
    }
    let syms = elf.symbols(old).map_err(bad)?;
    let mut needed = vec![false; syms.len()];
    for obj in out.iter().filter(|obj| obj.section.link as usize == src) {
        let s = &obj.section;
        match s.kind {
            4 | 9 => {
                let width = if s.kind == 4 { 24 } else { 16 };
                if !obj.content.len().is_multiple_of(width) {
                    return Err(bad("invalid relocations"));
                }
                for rel in obj.content.chunks_exact(width) {
                    let i = word(&rel[12..]) as usize;
                    *needed
                        .get_mut(i)
                        .ok_or_else(|| bad("invalid relocation symbol"))? = true;
                }
            }
            17 => {
                *needed
                    .get_mut(s.info as usize)
                    .ok_or_else(|| bad("invalid signature"))? = true
            }
            _ => return Err(bad("unsupported symbol index reference")),
        }
    }
    let mut strings = vec![0];
    let mut records = Vec::new();
    for (i, sym) in syms.iter().enumerate() {
        let name = sym.name;
        let kind = sym.info & 15;
        let mut binding = sym.info >> 4;
        let section = symbol_ref(map, sym.shndx)?;
        let keep = args.matches("keep-symbol", name)
            || (kind == 3 && args.has("keep-section-symbols"))
            || (kind == 4 && args.has("keep-file-symbols"));
        let unneeded = args.has("strip-unneeded");
        let mapping = elf.machine == 183 && binding == 0 && kind == 0 && sym.mapping();
        let remove = all
            || args.matches("strip-symbol", name)
            || (kind == 4 && args.has("strip-debug"))
            || (!needed[i]
                && (args.matches("strip-unneeded-symbol", name)
                    || (kind == 3 && args.has("strip-debug"))
                    || (unneeded
                        && !mapping
                        && (elf.kind != 1 || binding == 0 || sym.shndx == 0))
                    || (binding == 0
                        && ((args.has("discard-all") && !mapping && !matches!(kind, 3 | 4))
                            || (args.has("discard-locals") && name.starts_with(b".L"))))));
        if i > 0 && ((sym.shndx != 0 && section == 0) || (remove && !keep)) {
            if needed[i] {
                return Err(bad("symbol still used by a relocation or group"));
            }
            continue;
        }
        let mut bytes = old.data[i * 24..i * 24 + 24].to_vec();
        if i > 0 {
            if matches!(binding, 1 | 2)
                && sym.shndx != 0
                && (args.matches("localize-symbol", name)
                    || (args.has("keep-global-symbol")
                        && !args.matches("keep-global-symbol", name))
                    || (args.has("localize-hidden") && matches!(sym.other & 3, 1 | 2)))
            {
                binding = 0
            } else if args.matches("globalize-symbol", name) {
                binding = 1
            } else if binding == 1 && (args.has("weaken") || args.matches("weaken-symbol", name)) {
                binding = 2
            }
            let mut new = name;
            for spec in args.values("redefine-sym") {
                let (from, to) = pair(spec)?;
                if from == name {
                    new = to
                }
            }
            let mut value = Vec::new();
            if args.has("remove-leading-char") {
                new = new.strip_prefix(b"_").unwrap_or(new);
            }
            if !new.is_empty() {
                value.extend(args.get("prefix-symbols").unwrap_or_default());
                value.extend(new)
            }
            bytes[..4].copy_from_slice(&insert(&mut strings, &value)?.to_le_bytes());
            bytes[4] = binding << 4 | kind;
            bytes[6..8].copy_from_slice(&section.to_le_bytes());
        }
        records.push((i, bytes));
    }
    records.sort_by_key(|(_, bytes)| bytes[4] >> 4 != 0);
    let mut indices = vec![0; syms.len()];
    out[table].content.clear();
    out[table].section.info = 0;
    for (i, (old, bytes)) in records.into_iter().enumerate() {
        indices[old] = i as u32;
        if bytes[4] >> 4 == 0 {
            out[table].section.info += 1
        }
        out[table].content.extend(bytes);
    }
    out[names].content = strings;
    for obj in out
        .iter_mut()
        .filter(|obj| obj.section.link as usize == src)
    {
        let s = &mut obj.section;
        if s.kind == 17 {
            s.info = map_lookup(&indices, s.info)?
        } else {
            for rel in obj
                .content
                .chunks_exact_mut(if s.kind == 4 { 24 } else { 16 })
            {
                let n = map_lookup(&indices, word(&rel[12..]))?;
                rel[12..16].copy_from_slice(&n.to_le_bytes());
            }
        }
    }
    Ok(())
}

fn flags(value: &[u8]) -> Result<u64> {
    let mut f = 1;
    for flag in value.split(|b| *b == b',') {
        match flag {
            b"alloc" => f |= 2,
            b"readonly" => f &= !1,
            b"code" => f |= 4,
            b"merge" => f |= 16,
            b"strings" => f |= 32,
            b"exclude" => f |= 0x80000000,
            b"load" | b"contents" | b"data" | b"noload" | b"debug" => {}
            _ => return Err(bad("unknown section flag")),
        }
    }
    Ok(f)
}

fn modify(obj: &mut Output, args: &Args) -> Result<()> {
    let s = &mut obj.section;
    let original = &obj.name[..];
    let mut name = original;
    for spec in args.values("rename-section") {
        let (old, new) = pair(spec)?;
        if original == old {
            let mut it = new.splitn(2, |b| *b == b',');
            name = it.next().unwrap();
            if let Some(v) = it.next() {
                s.flags = flags(v)?
            }
        }
    }
    for spec in args.values("update-section") {
        let (old, file) = pair(spec)?;
        if original == old {
            obj.content = fs::read(path(file))?;
            s.kind = 1
        }
    }
    for spec in args.values("set-section-flags") {
        let (old, v) = pair(spec)?;
        if original == old {
            s.flags = flags(v)?
        }
    }
    for spec in args.values("set-section-alignment") {
        let (old, v) = pair(spec)?;
        if original == old {
            s.align = number(v)?;
            if !s.align.is_power_of_two() {
                return Err(bad("invalid alignment"));
            }
        }
    }
    let prefix = if s.flags & 2 != 0 {
        args.get("prefix-alloc-sections")
    } else {
        None
    }
    .or_else(|| args.get("prefix-sections"));
    obj.name = [prefix.unwrap_or_default(), name].concat();
    if let Some(v) = args.get("reverse-bytes").filter(|_| s.kind == 1) {
        let width = number(v)? as usize;
        if width == 0 || !obj.content.len().is_multiple_of(width) {
            return Err(bad("invalid reversal group"));
        }
        for chunk in obj.content.chunks_exact_mut(width) {
            chunk.reverse()
        }
    }
    if let Some(v) = args.get("interleave").filter(|_| s.kind == 1) {
        let stride = if v.is_empty() { 4 } else { number(v)? as usize };
        let index = number(
            args.get("byte")
                .ok_or_else(|| bad("missing interleave byte"))?,
        )? as usize;
        let width = args
            .get("interleave-width")
            .map(number)
            .transpose()?
            .unwrap_or(1) as usize;
        if width == 0 || width > stride || index > stride - width {
            return Err(bad("invalid interleave range"));
        }
        let mut i = 0;
        obj.content.retain(|_| {
            let offset = i % stride;
            i += 1;
            offset >= index && offset < index + width
        });
    }
    Ok(())
}

fn binary(elf: &Elf, out: &[Output], args: &Args) -> Result<Vec<u8>> {
    let mut spans = Vec::new();
    for obj in out {
        let s = &obj.section;
        if s.flags & 2 == 0 || obj.content.is_empty() {
            continue;
        }
        let mut addr = s.addr;
        for p in &elf.programs {
            if p.kind == 1 && s.addr >= p.addr && s.addr - p.addr < p.memsz {
                addr = p
                    .paddr
                    .checked_add(s.addr - p.addr)
                    .ok_or_else(|| bad("invalid load address"))?;
                break;
            }
        }
        spans.push((addr, &obj.content))
    }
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

fn grow(data: &mut Vec<u8>, n: usize, fill: u8) -> Result<()> {
    if n > data.len() {
        if n - data.len() > 256 * 1024 * 1024 {
            return Err(bad("section gap too large"));
        }
        data.try_reserve(n - data.len())
            .map_err(|_| bad("output too large"))?;
        data.resize(n, fill)
    }
    Ok(())
}

fn plan<'a>(elf: &Elf<'a>, args: &Args, all: bool, debug: bool) -> Result<Vec<Output<'a>>> {
    let mut removed = vec![false; elf.sections.len()];
    let omit_symbols = all
        && !args.has("keep-symbol")
        && !args.has("keep-file-symbols")
        && !args.has("keep-section-symbols");
    for (i, s) in elf.sections.iter().enumerate().skip(1) {
        let n = s.name;
        let dwo = n.ends_with(b".dwo");
        let dbg = n.starts_with(b".debug")
            || n.starts_with(b".zdebug")
            || n.starts_with(b".stab")
            || n == b".gdb_index";
        let selected = args.has("only-section")
            && !args.matches("only-section", n)
            && !matches!(s.kind, 2 | 3 | 4 | 9);
        removed[i] |= (selected
            || args.matches("remove-section", n)
            // SHT_LLVM_ADDRSIG carries symbol indices. Omit this optional
            // hint so a linker conservatively treats addresses as significant.
            || (s.kind == 0x6fff_4c03 && s.flags & 2 == 0)
            || (debug && dbg)
            || (args.has("strip-dwo") && dwo)
            || (args.has("extract-dwo") && !dwo)
            || (omit_symbols && s.kind == 2))
            && !args.matches("keep-section", n);
        if s.kind == 2 && removed[i] && s.link as usize != elf.shstrndx {
            let index = s.link as usize;
            if elf.sections.get(index).is_none_or(|sec| sec.kind != 3) {
                return Err(bad("bad symbol string table"));
            }
            removed[index] = true;
        }
    }
    for (i, s) in elf.sections.iter().enumerate().skip(1) {
        if matches!(s.kind, 4 | 9 | 17 | 18) {
            removed[i] |= *removed
                .get(s.link as usize)
                .ok_or_else(|| bad("invalid link"))?;
        }
        if matches!(s.kind, 4 | 9) {
            let target = elf
                .sections
                .get(s.info as usize)
                .ok_or_else(|| bad("invalid relocation target"))?;
            removed[i] |=
                removed[s.info as usize] || args.matches("remove-relocations", target.name);
        }
    }
    let mut out = Vec::new();
    for (i, s) in elf.sections.iter().enumerate() {
        if i == elf.shstrndx || removed[i] {
            continue;
        }
        let mut obj = Output {
            src: i,
            section: s.clone(),
            name: s.name.to_vec(),
            content: s.data.to_vec(),
        };
        if i > 0 {
            modify(&mut obj, args)?;
            if (args.has("only-keep-debug") && s.flags & 2 != 0 && s.kind != 7)
                || (args.has("extract-symbol") && !matches!(s.kind, 2 | 3))
            {
                obj.section.kind = 8;
                obj.content.clear()
            }
        }
        out.push(obj);
    }
    for spec in args.values("update-section") {
        let (name, _) = pair(spec)?;
        if elf.section(name).is_none() {
            return Err(bad("section to update not found"));
        }
    }
    for key in ["add-section", "add-gnu-debuglink"] {
        for item in args.values(key) {
            let (name, content, align) = if key == "add-section" {
                let (name, file) = pair(item)?;
                (name, fs::read(path(file))?, 1)
            } else {
                let crc = bu_crc::crc32(0, &fs::read(path(item))?);
                let mut link = path(item)
                    .file_name()
                    .ok_or_else(|| bad("empty name"))?
                    .as_bytes()
                    .to_vec();
                link.push(0);
                link.resize(link.len().next_multiple_of(4), 0);
                link.extend(crc.to_le_bytes());
                (b".gnu_debuglink".as_slice(), link, 4)
            };
            if out.iter().any(|obj| obj.name == name) {
                return Err(bad("duplicate section name"));
            }
            let mut obj = Output {
                src: 0,
                section: Section {
                    kind: 1,
                    // New sections start without SHF_WRITE. Explicit flags
                    // are applied below, just as for existing sections.
                    align,
                    ..Default::default()
                },
                name: name.to_vec(),
                content,
            };
            modify(&mut obj, args)?;
            out.push(obj);
        }
    }
    out.push(Output {
        src: elf.shstrndx,
        section: Section {
            kind: 3,
            align: 1,
            ..Default::default()
        },
        name: b".shstrtab".to_vec(),
        content: Vec::new(),
    });
    Ok(out)
}

// Describe a flat input as a relocatable data object. It then takes the
// same section, symbol, and serialization path as an existing ELF input.
pub(super) fn from_binary(input: &[u8], filename: &[u8], args: &Args) -> Result<Vec<u8>> {
    let machine: u16 = match args.get("output-target") {
        Some(b"elf64-littleaarch64") => 183,
        Some(b"elf64-x86-64") => 62,
        Some(b"binary") => 0,
        _ => return Err(bad("select an output target for binary input")),
    };
    if let Some(arch) = args.get("binary-architecture") {
        match (machine, arch) {
            (183, b"aarch64") | (62, b"i386:x86-64" | b"x86-64") => {}
            _ => return Err(bad("incompatible binary architecture")),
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
        let offset = insert(&mut names, &[prefix, suffix].concat())?;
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
    transform(&elf, args, false)
}

pub(super) fn transform(elf: &Elf, args: &Args, strip: bool) -> Result<Vec<u8>> {
    if elf.shstrndx == 0 || elf.sections.len() >= 0xff00 {
        return Err(bad("missing or extended section table"));
    }
    if args.has("only-section") && args.has("remove-section") {
        return Err(bad("conflicting section selectors"));
    }
    if args.has("strip-section-headers") && elf.programs.is_empty() {
        return Err(bad("cannot remove the only directory in an object"));
    }
    let implicit = strip
        && ![
            "strip-debug",
            "strip-unneeded",
            "strip-symbol",
            "discard-all",
            "discard-locals",
            "only-keep-debug",
            "strip-dwo",
            "remove-section",
            "remove-relocations",
        ]
        .iter()
        .any(|k| args.has(k));
    let all = implicit || args.has("strip-all") || args.has("strip-section-headers");
    let debug = all
        || args.has("strip-debug")
        || args.has("strip-unneeded")
        || (strip && args.has("discard-all"));
    let mut out = plan(elf, args, all, debug)?;
    if args.get("output-target") == Some(b"binary") {
        return binary(elf, &out, args);
    }
    if args.has("gap-fill") || args.has("pad-to") {
        return Err(bad("padding requires binary output"));
    }
    let relocatable = strip && elf.kind == 1 && elf.programs.is_empty();
    if relocatable {
        // Relocatable objects use separate symbol and section strings.
        // Keep relocation headers next to their targets, with the static
        // symbol table and its names at the end of the directory.
        if let Some(i) = out.iter().position(|o| o.section.kind == 2) {
            let mut table = out.remove(i);
            let strings = if table.section.link as usize == elf.shstrndx {
                table.section.link = 0;
                Output {
                    src: 0,
                    name: b".strtab".to_vec(),
                    section: Section {
                        kind: 3,
                        align: 1,
                        ..Default::default()
                    },
                    content: Vec::new(),
                }
            } else {
                let pos = out
                    .iter()
                    .position(|o| o.src != 0 && o.src == table.section.link as usize)
                    .ok_or_else(|| bad("missing symbol names"))?;
                out.remove(pos)
            };
            let end = out.len() - 1;
            out.splice(end..end, [table, strings]);
        }
    }
    if out.len() >= 0xff00 {
        return Err(bad("too many output sections"));
    }
    let mut map = vec![0; elf.sections.len()];
    for (i, obj) in out.iter().enumerate() {
        if obj.src != 0 {
            map[obj.src] = i as u32
        }
    }
    for i in 1..out.len() {
        match out[i].section.kind {
            2 => symbols(elf, args, all, &map, &mut out, i)?,
            11 => {
                for sym in out[i].content.chunks_exact_mut(24) {
                    let old = u16::from_le_bytes([sym[6], sym[7]]);
                    sym[6..8].copy_from_slice(&symbol_ref(&map, old)?.to_le_bytes());
                }
            }
            17 => {
                let mut members = Vec::new();
                for (j, entry) in out[i].content.chunks_exact(4).enumerate() {
                    if j == 0 {
                        members.extend(entry);
                        continue;
                    }
                    let idx = map_lookup(&map, word(entry))?;
                    if idx != 0 {
                        members.extend(idx.to_le_bytes())
                    }
                }
                out[i].content = members;
            }
            18 => return Err(bad("extended symbol indices not supported")),
            _ => {}
        }
    }

    // Keep the loader's original byte ranges. Non-loadable data follows
    // the final segment, with each section's own alignment.
    let mut end = 64;
    let debug_only = args.has("only-keep-debug") || args.has("extract-symbol");
    if !elf.programs.is_empty() {
        end = elf.phoff as usize + elf.programs.len() * 56;
        if !debug_only {
            for p in &elf.programs {
                end = end.max(p.offset as usize + p.filesz as usize)
            }
        }
    }
    let mut data = elf.bytes[..end].to_vec();
    if debug_only {
        for i in 0..elf.programs.len() {
            let off = elf.phoff as usize + i * 56;
            data[off + 8..off + 16].fill(0);
            data[off + 32..off + 40].fill(0);
        }
    }
    let mut entry = elf.entry;
    if let Some(v) = args.get("set-start") {
        entry = number(v)?
    }
    if let Some(v) = args.get("adjust-start") {
        entry = if let Some(n) = v.strip_prefix(b"-") {
            entry.wrapping_sub(number(n)?)
        } else {
            entry.wrapping_add(number(v)?)
        };
    }
    data[24..32].copy_from_slice(&entry.to_le_bytes());
    let mut offsets = vec![0; out.len()];
    let last = out.len() - 1;
    // A single string table may back both the static symbols and section
    // names. Keep the offsets already assigned to retained symbols.
    let mut names = std::mem::take(&mut out[last].content);
    if names.is_empty() {
        names.push(0);
    }
    let mut relocation_names = vec![None; elf.sections.len()];
    if relocatable {
        for (i, obj) in out
            .iter()
            .enumerate()
            .filter(|(_, o)| matches!(o.section.kind, 4 | 9))
        {
            relocation_names[obj.section.info as usize] = Some(i);
        }
        for i in 1..last {
            if out[i].section.kind == 2 {
                offsets[i] = insert(&mut names, &out[i].name)?;
                offsets[i + 1] = insert(&mut names, &out[i + 1].name)?;
            }
        }
    }
    offsets[last] = insert(&mut names, &out[last].name)?;
    for i in 1..last {
        if offsets[i] != 0 {
            continue;
        }
        if relocatable {
            // A relocation name also supplies its target's name as a suffix.
            if let Some(j) =
                relocation_names[out[i].src].filter(|&j| out[j].name.ends_with(&out[i].name))
            {
                let rel = &out[j];
                if offsets[j] == 0 {
                    offsets[j] = insert(&mut names, &rel.name)?;
                }
                offsets[i] = offsets[j] + (rel.name.len() - out[i].name.len()) as u32;
                continue;
            }
        }
        offsets[i] = insert(&mut names, &out[i].name)?
    }
    out[last].content = names;
    // Relocation contents follow symbols and strings on disk even when
    // the section directory lists them earlier.
    if relocatable {
        for relocations in [false, true] {
            for obj in &mut out[1..last] {
                let s = &mut obj.section;
                if matches!(s.kind, 4 | 9) != relocations {
                    continue;
                }
                align(&mut data, s.align)?;
                s.offset = data.len() as u64;
                if s.kind != 8 {
                    data.extend(&obj.content);
                }
            }
        }
    }
    let mut directory = vec![0; 64];
    for (i, obj) in out.iter_mut().enumerate().skip(1) {
        let s = &mut obj.section;
        let before = &elf.sections[obj.src];
        let fixed =
            !debug_only && !elf.programs.is_empty() && obj.src != 0 && before.flags & 2 != 0;
        if s.kind != 8 {
            s.size = obj.content.len() as u64;
            if fixed {
                if s.size != before.size || before.kind == 8 {
                    return Err(bad("cannot resize a mapped section"));
                }
                let at = s.offset as usize;
                if at < 64 || at + obj.content.len() > end {
                    return Err(bad("invalid mapped section extent"));
                }
                data[at..at + obj.content.len()].copy_from_slice(&obj.content);
            } else if !relocatable || i == last {
                align(&mut data, s.align)?;
                s.offset = data.len() as u64;
                data.extend(&obj.content);
            }
        } else if !fixed && !relocatable {
            s.offset = data.len() as u64;
        }
        if s.kind == 2 && s.link == 0 && relocatable {
            s.link = (i + 1) as u32;
        } else if s.link != 0 {
            s.link = map_lookup(&map, s.link)?;
            if s.link == 0 {
                return Err(bad("retained section links to removed section"));
            }
        }
        if matches!(s.kind, 4 | 9) || s.flags & 0x40 != 0 {
            s.info = map_lookup(&map, s.info)?
        }
        directory.extend(offsets[i].to_le_bytes());
        directory.extend(s.kind.to_le_bytes());
        for value in [s.flags, s.addr, s.offset, s.size] {
            directory.extend(value.to_le_bytes())
        }
        directory.extend(s.link.to_le_bytes());
        directory.extend(s.info.to_le_bytes());
        directory.extend(s.align.to_le_bytes());
        directory.extend(s.entsize.to_le_bytes());
    }
    if args.has("strip-section-headers") {
        data.truncate(end);
        data[40..48].fill(0);
        data[58..64].fill(0);
    } else {
        align(&mut data, 8)?;
        let start = data.len() as u64;
        data[40..48].copy_from_slice(&start.to_le_bytes());
        data[60..62].copy_from_slice(&(out.len() as u16).to_le_bytes());
        data[62..64].copy_from_slice(&(last as u16).to_le_bytes());
        data.extend(directory);
    }
    let result = Elf::parse(&data).map_err(bad)?;
    for section in &result.sections {
        if matches!(section.kind, 2 | 11) {
            result.symbols(section).map_err(bad)?;
        }
    }
    Ok(data)
}
fn align(data: &mut Vec<u8>, align: u64) -> Result<()> {
    let a = align.max(1) as usize;
    if !a.is_power_of_two() {
        return Err(bad("invalid section alignment"));
    }
    let end = data
        .len()
        .checked_next_multiple_of(a)
        .ok_or_else(|| bad("alignment overflow"))?;
    grow(data, end, 0)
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
        let bytes = from_binary(b"data", b"asset", &import).unwrap();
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
        let output = transform(&elf, &rename, false).unwrap();
        let parsed = Elf::parse(&output).unwrap();
        let table = parsed.section(b".symtab").unwrap();
        assert_eq!(parsed.symbols(table).unwrap()[1].name, b"first");
        assert_eq!(parsed.section(b".data").unwrap().data, b"data");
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
        let bytes = from_binary(&[0; 8], b"asset", &import).unwrap();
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
        let output = transform(&elf, &localize, false).unwrap();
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
        assert_eq!(
            transform(&elf, &remove, true).unwrap_err().to_string(),
            "symbol still used by a relocation or group"
        );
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
        let mut bytes = from_binary(&payload, b"asset", &import).unwrap();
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
        let output = transform(&elf, &Args::default(), true).unwrap();
        let image = Elf::parse(&output).unwrap();
        assert!(image.section(b".symtab").is_none());
        assert_eq!(image.programs[0].data, b"loaded");
        assert_eq!(image.section(b".data").unwrap().offset, 120);
    }
}
