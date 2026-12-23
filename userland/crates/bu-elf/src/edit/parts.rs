//! The sections of the object under construction, and every option that changes one.
use super::*;

pub(super) const ALLOC: u64 = 2;
const WRITE: u64 = 1;
const GROUPED: u64 = 0x200;
/// SHF_X86_64_LARGE, AMD64 psABI "Section Attribute Flags".
const LARGE: u64 = 0x1000_0000;
pub(super) const COMMON: u16 = 0xfff2;

/// One relocation. The symbol is an index into the input's table.
pub(super) struct Row {
    pub offset: u64,
    pub kind: u32,
    pub symbol: u32,
    pub addend: u64,
}

/// The relocations against one section: SHT_RELA (4) or SHT_REL (9).
pub(super) struct Rows {
    pub kind: u32,
    pub rows: Vec<Row>,
}

/// A section of the output. An input section keeps its input index, and a section
/// that does not reach the output stays in the list with `gone` set.
#[derive(Default)]
pub(super) struct Part {
    pub name: Vec<u8>,
    pub kind: u32,
    pub flags: u64,
    pub addr: u64,
    /// The load address, which only `-O binary` and program headers show.
    pub lma: u64,
    pub offset: u64,
    pub size: u64,
    /// Input indices.
    pub link: u32,
    pub info: u32,
    pub align: u64,
    pub entsize: u64,
    pub data: Vec<u8>,
    pub rows: Option<Rows>,
    pub gone: bool,
    /// The section occupied a fixed place in the input image.
    pub mapped: bool,
}

impl Part {
    pub fn live(&self) -> bool {
        !self.gone
    }
    pub fn debugging(&self) -> bool {
        let n = &self.name;
        self.flags & ALLOC == 0
            && (n.starts_with(b".debug")
                || n.starts_with(b".zdebug")
                || n.starts_with(b".stab")
                || n.starts_with(b".gnu.debuglto_.debug_")
                || n.starts_with(b".gnu.linkonce.wi.")
                || n == b".gdb_index")
    }
    fn dwo(&self) -> bool {
        self.name.ends_with(b".dwo")
    }
    /// The name of the section that holds the relocations.
    pub fn relocation_name(&self) -> Option<Vec<u8>> {
        let prefix: &[u8] = match self.rows.as_ref()?.kind {
            4 => b".rela",
            _ => b".rel",
        };
        Some([prefix, &self.name].concat())
    }
    /// Change the section into one that takes no space in the file.
    pub fn hollow(&mut self) {
        self.kind = 8;
        self.data.clear();
        self.flags &= !0x40;
    }
}

/// Read the sections. The static symbol table, its strings, the section names, and
/// the relocations that belong to a section are rebuilt at the end, so they are `gone` here.
pub(super) fn load(elf: &Elf) -> Result<(Vec<Part>, Option<usize>)> {
    let mut parts = Vec::new();
    for s in &elf.sections {
        let lma = elf
            .programs
            .iter()
            .find(|p| p.kind == 1 && s.addr >= p.addr && s.addr - p.addr < p.memsz)
            .map_or(s.addr, |p| p.paddr.wrapping_add(s.addr - p.addr));
        parts.push(Part {
            name: s.name.to_vec(),
            kind: s.kind,
            flags: s.flags,
            addr: s.addr,
            lma,
            offset: s.offset,
            size: s.size,
            link: s.link,
            info: s.info,
            align: s.align,
            entsize: s.entsize,
            data: s.data.to_vec(),
            rows: None,
            // SHT_LLVM_ADDRSIG names symbols by index. Without this optional hint a
            // linker conservatively treats every address as significant.
            gone: s.kind == 0x6fff_4c03,
            mapped: !elf.programs.is_empty() && s.flags & ALLOC != 0,
        });
    }
    let table = elf.sections.iter().position(|s| s.kind == 2);
    parts[0].gone = true;
    parts[elf.shstrndx].gone = true;
    if let Some(table) = table {
        parts[table].gone = true;
        match parts.get_mut(elf.sections[table].link as usize) {
            Some(names) if names.kind == 3 && names.flags & ALLOC == 0 => names.gone = true,
            _ => return Err(bad("missing symbol names")),
        }
    }
    for (i, s) in elf.sections.iter().enumerate() {
        match s.kind {
            4 | 9 if s.flags & ALLOC == 0 => {
                if table != Some(s.link as usize) {
                    return Err(bad("invalid relocation symbols"));
                }
                let step = if s.kind == 4 { 24 } else { 16 };
                if !s.data.len().is_multiple_of(step) {
                    return Err(bad("invalid relocations"));
                }
                let target = parts
                    .get_mut(s.info as usize)
                    .filter(|p| !matches!(p.kind, 4 | 9))
                    .filter(|p| p.rows.is_none())
                    .ok_or_else(|| bad("invalid relocation target"))?;
                let rows = s.data.chunks_exact(step).map(|r| Row {
                    offset: long(r),
                    kind: word(&r[8..]),
                    symbol: word(&r[12..]),
                    addend: if step == 24 { long(&r[16..]) } else { 0 },
                });
                target.rows = Some(Rows {
                    kind: s.kind,
                    rows: rows.collect(),
                });
                parts[i].gone = true;
            }
            18 => return Err(bad("extended symbol indices not supported")),
            _ => {}
        }
    }
    Ok((parts, table))
}

/// Mark the sections that the options leave out.
pub(super) fn select(parts: &mut [Part], args: &Args, mode: &Mode) -> Result<()> {
    if args.has("only-section") && args.has("remove-section") {
        let both = |p: &&Part| {
            args.matches("only-section", &p.name) && args.matches("remove-section", &p.name)
        };
        if let Some(p) = parts.iter().filter(|p| p.live()).find(both) {
            return Err(
                args.report(&[b"error: ", &p.name[..], b" both copied and removed"].concat())
            );
        }
    }
    for p in parts.iter_mut().filter(|p| p.live()) {
        let named = args.matches("keep-section", &p.name);
        p.gone = !named
            && (args.matches("remove-section", &p.name)
                || (args.has("only-section") && !args.matches("only-section", &p.name))
                || (mode.debug && p.debugging())
                || (args.has("strip-dwo") && p.dwo())
                || (args.has("extract-dwo") && !p.dwo()));
        if let Some(name) = p.relocation_name() {
            if args.matches("remove-relocations", &p.name) || args.matches("remove-section", &name)
            {
                p.rows = None
            }
        }
        if args.has("extract-dwo") {
            p.rows = None
        }
    }
    Ok(())
}

/// Drop the groups that have no signature or no members, and ungroup what they held.
pub(super) fn ungroup(elf: &Elf, parts: &mut [Part], args: &Args, mode: &Mode) -> Result<()> {
    for i in 0..parts.len() {
        if parts[i].kind != 17 {
            continue;
        }
        let members: Vec<usize> = parts[i]
            .data
            .chunks_exact(4)
            .skip(1)
            .map(|m| word(m) as usize)
            .collect();
        if members.iter().any(|&m| m >= parts.len()) {
            return Err(bad("invalid group member"));
        }
        let signed = !mode.all || {
            let table = elf.sections.get(parts[i].link as usize);
            let symbols = elf.symbols(table.ok_or_else(|| bad("invalid group"))?);
            symbols
                .map_err(bad)?
                .get(parts[i].info as usize)
                .is_some_and(|s| args.matches("keep-symbol", s.name))
        };
        if !signed || members.iter().all(|&m| parts[m].gone) {
            parts[i].gone = true;
        }
        if parts[i].gone {
            for m in members {
                parts[m].flags &= !GROUPED;
            }
        }
    }
    Ok(())
}

const FLAGS: &str = "alloc, load, noload, readonly, debug, code, data, rom, exclude, contents, merge, strings, (COFF specific) share, (ELF x86-64 specific) large";

#[derive(Clone, Copy, Default)]
struct Wanted {
    flags: u64,
    contents: bool,
}

fn wanted(args: &Args, machine: u16, value: &[u8], place: &[u8]) -> Result<Wanted> {
    let mut f = Wanted {
        flags: WRITE,
        ..Default::default()
    };
    for flag in value.split(|b| *b == b',') {
        match &flag.to_ascii_lowercase()[..] {
            b"alloc" => f.flags |= ALLOC,
            b"readonly" => f.flags &= !WRITE,
            b"code" => f.flags |= 4,
            b"merge" => f.flags |= 16,
            b"strings" => f.flags |= 32,
            b"exclude" => f.flags |= 0x8000_0000,
            b"contents" | b"load" => f.contents = true,
            b"noload" | b"data" | b"debug" | b"rom" => {}
            b"share" => {
                let text = b"Note - dropping 'share' flag as output format is not COFF";
                args.report(&[place, text].concat());
            }
            b"large" if machine == 62 => f.flags |= LARGE,
            b"large" => {
                return Err(args.report(&[place, b"'large' flag is ELF x86-64 specific"].concat()));
            }
            _ => {
                args.report(&[b"unrecognized section flag `", flag, b"'"].concat());
                return Err(args.report(format!("supported flags: {FLAGS}").as_bytes()));
            }
        }
    }
    Ok(f)
}

impl Part {
    fn set_flags(&mut self, new: Wanted) -> Result<()> {
        // The bits that say how the contents are encoded or grouped are not the user's to drop.
        let kept = self.flags & (0x40 | GROUPED | crate::contents::COMPRESSED);
        self.flags = new.flags | kept;
        if self.kind == 8 && (new.contents || new.flags & ALLOC == 0) {
            self.kind = 1;
            self.data.clear();
            rewrite::grow(&mut self.data, self.size as usize, 0)?;
        } else if self.kind == 7 {
            self.kind = 1;
        }
        Ok(())
    }
}

/// An address change: `=`, `+`, or `-`, and a number.
#[derive(Clone, Copy)]
pub(super) enum Change {
    Set(u64),
    Add(u64),
}
impl Change {
    pub fn delta(value: &[u8]) -> Result<Self> {
        Ok(Self::Add(match value.split_first() {
            Some((b'-', n)) => number(n)?.wrapping_neg(),
            Some((b'+', n)) => number(n)?,
            _ => number(value)?,
        }))
    }
    pub fn apply(self, old: u64) -> u64 {
        match self {
            Self::Set(n) => n,
            Self::Add(n) => old.wrapping_add(n),
        }
    }
}

pub(super) fn address(option: &[u8]) -> Result<(&[u8], Change)> {
    let at = option
        .iter()
        .rposition(|b| matches!(b, b'=' | b'+' | b'-'))
        .filter(|&i| i > 0)
        .ok_or_else(|| bad("bad format for a section address"))?;
    let value = number(&option[at + 1..])?;
    let change = match option[at] {
        b'=' => Change::Set(value),
        b'+' => Change::Add(value),
        _ => Change::Add(value.wrapping_neg()),
    };
    Ok((&option[..at], change))
}

/// The later options win, as they do for a repeated `--change-section-address`.
fn addresses(parts: &mut [Part], args: &Args) -> Result<()> {
    if let Some(all) = args.get("change-addresses") {
        let change = Change::delta(all)?;
        for p in parts.iter_mut().filter(|p| p.live()) {
            // Sections past the loaded image have no address of their own.
            p.addr = change.apply(p.addr);
            p.lma = change.apply(p.lma);
        }
    }
    for (option, vma, lma) in [
        ("change-section-address", true, true),
        ("change-section-vma", true, false),
        ("change-section-lma", false, true),
    ] {
        for spec in args.values(option) {
            let (pattern, change) = address(spec)?;
            let mut used = false;
            for p in parts.iter_mut().filter(|p| p.live()) {
                if glob(pattern, &p.name) {
                    used = true;
                    if vma {
                        p.addr = change.apply(p.addr)
                    }
                    if lma {
                        p.lma = change.apply(p.lma)
                    }
                }
            }
            if used || !args.warnings {
                continue;
            }
            for (set, name) in [(vma, "vma"), (lma, "lma")] {
                if set {
                    let value = spec[pattern.len()..].to_vec();
                    let words = [
                        format!("--change-section-{name} ").as_bytes(),
                        pattern,
                        &value,
                        b" never used",
                    ]
                    .concat();
                    args.report(&words);
                }
            }
        }
    }
    Ok(())
}

/// Append the sections that `--add-section` and `--add-gnu-debuglink` ask for.
fn append(parts: &mut Vec<Part>, args: &Args, dest: &[u8]) -> Result<()> {
    let mut add = |name: &[u8], data: Vec<u8>, align| {
        if parts.iter().any(|p| p.live() && p.name == name) {
            return Err(args.report(
                &[
                    dest,
                    b": can't add section '",
                    name,
                    b"': it already exists",
                ]
                .concat(),
            ));
        }
        parts.push(Part {
            name: name.to_vec(),
            kind: 1,
            align,
            size: data.len() as u64,
            data,
            ..Default::default()
        });
        Ok(())
    };
    for item in args.values("add-section") {
        let (name, file) = pair(item)?;
        let data = fs::read(path(file)).map_err(|e| args.missing(file, &e))?;
        add(name, data, 1)?;
    }
    if let Some(file) = args.get("add-gnu-debuglink") {
        let bytes = fs::read(path(file)).map_err(|e| {
            let reason = bu_diag::file_error(&e);
            let text = b": cannot fill debug link section `";
            args.report(&[dest, text, file, b"': ", reason.as_bytes()].concat())
        })?;
        let mut link = path(file)
            .file_name()
            .ok_or_else(|| bad("empty name"))?
            .as_bytes()
            .to_vec();
        link.push(0);
        link.resize(link.len().next_multiple_of(4), 0);
        link.extend(bu_crc::crc32(0, &bytes).to_le_bytes());
        add(b".gnu_debuglink", link, 4)?;
    }
    Ok(())
}

/// Replace, reverse, thin out, compress, and expand contents.
fn contents(parts: &mut [Part], args: &Args) -> Result<()> {
    for spec in args.values("update-section") {
        let (name, file) = pair(spec)?;
        let part = parts
            .iter_mut()
            .find(|p| p.live() && p.name == name)
            .ok_or_else(|| {
                args.report(&[b"error: ", name, b" not found, can't be updated"].concat())
            })?;
        part.data = fs::read(path(file)).map_err(|e| args.missing(file, &e))?;
        // The old relocations do not describe the new contents.
        if let Some(rows) = &mut part.rows {
            rows.rows.clear()
        }
        if part.kind == 8 {
            part.kind = 1
        }
    }
    let live = || |p: &&mut Part| p.live() && !matches!(p.kind, 8 | 17);
    for p in parts.iter_mut().filter(live()) {
        if let Some(form) = args.compress {
            compression::expand(p, form)?;
            compression::compress(p, form)?;
        }
    }
    if let Some(v) = args.get("reverse-bytes") {
        let width = number(v)? as usize;
        for p in parts.iter_mut().filter(live()) {
            if !p.data.len().is_multiple_of(width) {
                let end = format!(" must be evenly divisible by {width}");
                return Err(args.report(
                    &[
                        b"cannot reverse bytes: length of section ",
                        &p.name[..],
                        end.as_bytes(),
                    ]
                    .concat(),
                ));
            }
            for chunk in p.data.chunks_exact_mut(width) {
                chunk.reverse()
            }
        }
    }
    if let Some((stride, first, width)) = args.interleave()? {
        for p in parts.iter_mut().filter(live()) {
            let mut at = 0;
            p.data.retain(|_| {
                let lane = at % stride;
                at += 1;
                (first..first + width).contains(&lane)
            });
            p.lma /= stride as u64;
        }
    }
    Ok(())
}

/// Apply every option that changes a section in place, then the new names.
pub(super) fn modify(parts: &mut Vec<Part>, args: &Args, machine: u16, dest: &[u8]) -> Result<()> {
    contents(parts, args)?;
    append(parts, args, dest)?;
    for spec in args.values("set-section-flags") {
        let (name, value) = pair(spec)?;
        for p in parts.iter_mut().filter(|p| glob(name, &p.name)) {
            let place = [dest, b"[", &p.name[..], b"]: "].concat();
            p.set_flags(wanted(args, machine, value, &place)?)?
        }
    }
    for spec in args.values("set-section-alignment") {
        let (name, value) = pair(spec)?;
        let align = number(value)?;
        if !align.is_power_of_two() {
            return Err(args.report(
                b"bad format for --set-section-alignment: alignment is not a power of two",
            ));
        }
        for p in parts.iter_mut().filter(|p| glob(name, &p.name)) {
            p.align = align
        }
    }
    addresses(parts, args)?;
    for p in parts.iter_mut().filter(|p| p.live()) {
        let mut name = p.name.clone();
        for spec in args.values("rename-section") {
            let (old, new) = pair(spec)?;
            if old == p.name {
                let mut fields = new.splitn(2, |b| *b == b',');
                name = fields.next().unwrap().to_vec();
                if let Some(value) = fields.next() {
                    let place = [dest, b"[", &p.name[..], b"]: "].concat();
                    p.set_flags(wanted(args, machine, value, &place)?)?
                }
            }
        }
        let prefix = args
            .get("prefix-alloc-sections")
            .filter(|_| p.flags & ALLOC != 0)
            .or_else(|| args.get("prefix-sections"));
        p.name = [prefix.unwrap_or_default(), &name].concat();
        if args.has("extract-symbol") {
            p.data.clear();
            p.size = 0;
            if let Some(rows) = &mut p.rows {
                rows.rows.clear()
            }
        } else if args.has("only-keep-debug") && p.flags & ALLOC != 0 && p.kind != 7 {
            p.hollow()
        }
    }
    Ok(())
}
