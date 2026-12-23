//! Which symbols reach the output, and under what name, binding, and order.
use super::{
    parts::{Part, COMMON},
    *,
};

const SECTION: u8 = 3;
const FILE: u8 = 4;
const LOCAL: u8 = 0;
const GLOBAL: u8 = 1;
const WEAK: u8 = 2;
const UNIQUE: u8 = 10;

#[derive(Default)]
pub(super) struct Entry {
    pub name: Vec<u8>,
    pub binding: u8,
    pub kind: u8,
    pub other: u8,
    /// A reserved index, or the index of a part.
    pub section: Place,
    pub value: u64,
    pub size: u64,
    /// The index in the input's table, or 0 for a new symbol.
    pub source: usize,
}

/// Where a symbol is defined.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Place {
    #[default]
    Undefined,
    Reserved(u16),
    Part(usize),
}

fn required(args: &Args, dest: &[u8], name: &[u8]) -> Error {
    args.report(&[dest, b": symbol `", name, b"' required but not present"].concat());
    args.report(&[dest, b": no symbols"].concat())
}

/// Choose the symbols, drop the relocations that lose theirs, and add the new ones.
pub(super) fn select(
    elf: &Elf,
    table: Option<usize>,
    parts: &mut [Part],
    args: &Args,
    mode: &Mode,
    dest: &[u8],
) -> Result<Vec<Entry>> {
    let input = match table {
        Some(table) => elf.symbols(&elf.sections[table]).map_err(bad)?,
        None => Vec::new(),
    };
    let object = elf.kind == 1;
    let mut needed = vec![false; input.len().max(1)];
    for p in parts.iter().filter(|p| p.live()) {
        let rows = p.rows.iter().flat_map(|r| r.rows.iter().map(|r| r.symbol));
        for symbol in rows.chain((p.kind == 17).then_some(p.info)) {
            *needed
                .get_mut(symbol as usize)
                .ok_or_else(|| bad("invalid relocation symbol"))? = true;
        }
    }
    let mut out: Vec<Entry> = Vec::new();
    for (i, sym) in input.iter().enumerate().skip(1) {
        let (kind, binding) = (sym.info & 15, sym.info >> 4);
        let place = match sym.shndx {
            0 => Place::Undefined,
            n if n >= 0xff00 => Place::Reserved(n),
            n => Place::Part(n.into()),
        };
        let home = match place {
            Place::Part(n) => Some(parts.get(n).ok_or_else(|| bad("invalid symbol section"))?),
            _ => None,
        };
        let gone = home.is_some_and(|p| p.gone);
        // The other options know a symbol by its new name. The symbol of a section
        // has no name of its own.
        let name = if kind == SECTION {
            sym.name.to_vec()
        } else {
            rename(sym.name, args)?
        };
        let own = match home {
            Some(p) if kind == SECTION => &p.name,
            _ => &name,
        };
        let local = !matches!(binding, GLOBAL | WEAK);
        let mapping = object && elf.machine == 183 && kind == 0 && sym.mapping();
        let named = |key| args.matches(key, own);
        let mut keep = if mode.all {
            false
        } else if args.has("extract-dwo") {
            kind == SECTION
        } else if needed[i] {
            true
        } else if home.is_none() && args.has("only-section") {
            false
        } else if matches!(kind, SECTION | FILE) {
            !mode.debug || args.has("discard-all")
        } else if args.has("strip-unneeded") {
            object && (mapping || (!local && place != Place::Undefined))
        } else {
            !(local
                && ((args.has("discard-all") && !mapping)
                    || (args.has("discard-locals") && own.starts_with(b".L"))))
        };
        if keep && named("strip-symbol") {
            if needed[i] {
                let end = b"' because it is named in a relocation";
                return Err(args.report(&[b"not stripping symbol `", &own[..], end].concat()));
            }
            keep = false;
        }
        if keep && !needed[i] && named("strip-unneeded-symbol") {
            keep = false
        }
        keep |= named("keep-symbol")
            || (kind == FILE && args.has("keep-file-symbols"))
            || (kind == SECTION && args.has("keep-section-symbols") && !mode.all && !mode.debug);
        if !keep || gone {
            if needed[i] && !mode.all {
                return Err(required(args, dest, own));
            }
            continue;
        }
        let mut entry = Entry {
            name: name.clone(),
            binding,
            kind,
            other: sym.other,
            section: place,
            value: sym.value,
            size: sym.size,
            source: i,
        };
        if let (Some(p), false) = (home, object) {
            // An executable's symbols hold addresses, so they move with their section.
            let moved = p.addr.wrapping_sub(elf.sections[sym.shndx as usize].addr);
            entry.value = entry.value.wrapping_add(moved);
        }
        if kind != SECTION {
            bind(&mut entry, own, args);
        }
        if sym.shndx == COMMON {
            match (args.get("elf-stt-common"), kind) {
                (Some(b"yes"), 1) => entry.kind = 5,
                (Some(b"no"), 5) => entry.kind = 1,
                _ => {}
            }
        }
        out.push(entry);
    }
    for spec in args.values("add-symbol") {
        add(&mut out, parts, args, spec, object)?;
    }
    // A symbol that --strip-all leaves out takes its relocations with it.
    let mut kept = vec![false; input.len().max(1)];
    kept[0] = !mode.all;
    out.iter().for_each(|e| kept[e.source] |= e.source != 0);
    for p in parts.iter_mut() {
        if let Some(rows) = &mut p.rows {
            // A removed section's relocations may name symbols that do not exist.
            rows.rows
                .retain(|r| kept.get(r.symbol as usize).copied().unwrap_or(false));
            if rows.rows.is_empty() && mode.all {
                p.rows = None
            }
        }
    }
    order(&mut out, parts, object);
    Ok(out)
}

fn rename(name: &[u8], args: &Args) -> Result<Vec<u8>> {
    let mut new = name;
    for spec in args.values("redefine-sym") {
        let (from, to) = pair(spec)?;
        if from == name {
            new = to;
            break;
        }
    }
    Ok([args.get("prefix-symbols").unwrap_or_default(), new].concat())
}

fn bind(entry: &mut Entry, name: &[u8], args: &Args) {
    let defined = match entry.section {
        Place::Undefined => false,
        Place::Reserved(n) => n != COMMON,
        Place::Part(_) => true,
    };
    let named = |key| args.matches(key, name);
    if matches!(entry.binding, GLOBAL | UNIQUE)
        && !matches!(entry.section, Place::Reserved(COMMON))
        && (args.has("weaken") || named("weaken-symbol"))
    {
        entry.binding = WEAK
    }
    if defined && entry.binding == LOCAL && named("globalize-symbol") {
        entry.binding = GLOBAL
    }
    if defined
        && matches!(entry.binding, GLOBAL | WEAK)
        && (named("localize-symbol")
            || (args.has("keep-global-symbol") && !named("keep-global-symbol"))
            || (args.has("localize-hidden") && matches!(entry.other & 3, 1 | 2)))
    {
        entry.binding = LOCAL
    }
}

const FLAGS: &str = "local, global, export, debug, function, weak, section, constructor, warning, indirect, file, object, synthetic, indirect-function, unique-object, before=<othersym>";

/// `--add-symbol NAME=[SECTION:]VALUE[,FLAG]...`
fn add(out: &mut Vec<Entry>, parts: &[Part], args: &Args, spec: &[u8], object: bool) -> Result<()> {
    let format = || args.report(b"bad format for --add-symbol");
    let at = spec.iter().position(|b| *b == b'=').ok_or_else(format)?;
    let (name, rest) = (&spec[..at], &spec[at + 1..]);
    let mut fields = rest.split(|b| *b == b',');
    let place = fields.next().unwrap_or_default();
    let (section, value) = match place.iter().position(|b| *b == b':') {
        Some(i) => (Some(&place[..i]), &place[i + 1..]),
        None => (None, place),
    };
    let mut entry = Entry {
        name: name.to_vec(),
        binding: 255,
        section: match section {
            None => Place::Reserved(0xfff1),
            Some(s) => Place::Part(
                parts
                    .iter()
                    .position(|p| p.live() && p.name == s)
                    .ok_or_else(|| args.report(&[b"Section ", s, b" not found"].concat()))?,
            ),
        },
        value: number(value).map_err(|_| format())?,
        ..Default::default()
    };
    let mut before = None;
    for flag in fields {
        match &flag.to_ascii_lowercase()[..] {
            b"local" => entry.binding = LOCAL,
            b"global" | b"export" => entry.binding = GLOBAL,
            b"weak" => entry.binding = WEAK,
            b"unique-object" => (entry.binding, entry.kind) = (UNIQUE, 1),
            b"function" => entry.kind = 2,
            b"object" => entry.kind = 1,
            b"indirect-function" => entry.kind = 10,
            b"section" => (entry.kind, entry.binding) = (SECTION, LOCAL),
            b"file" => (entry.kind, entry.binding) = (FILE, LOCAL),
            // These mark a symbol for other formats, and an ELF symbol has no bit for them.
            b"debug" | b"constructor" | b"warning" | b"indirect" | b"synthetic" => {}
            low if low.starts_with(b"before=") => before = Some(&flag[7..]),
            _ => {
                args.report(&[b"unrecognized symbol flag `", flag, b"'"].concat());
                return Err(args.report(format!("supported flags: {FLAGS}").as_bytes()));
            }
        }
    }
    if let (Place::Part(n), false) = (entry.section, object) {
        entry.value = entry.value.wrapping_add(parts[n].addr)
    }
    if entry.binding == 255 {
        entry.binding = if entry.kind == 10 { LOCAL } else { GLOBAL }
    }
    if entry.kind == SECTION {
        // Every ELF section already has the one symbol that it can use.
        return Ok(());
    }
    let at = before
        .and_then(|name| out.iter().position(|e| e.name == name))
        .unwrap_or(out.len());
    out.insert(at, entry);
    Ok(())
}

/// Locals come first (gABI, "Symbol Table"). An image names each of its sections,
/// so a section whose symbol went missing gets a new one after the other locals.
fn order(out: &mut Vec<Entry>, parts: &[Part], object: bool) {
    out.sort_by_key(|e| e.binding != LOCAL);
    if out.is_empty() || object {
        return;
    }
    let mut named = vec![false; parts.len()];
    for e in out.iter().filter(|e| e.kind == SECTION) {
        if let Place::Part(n) = e.section {
            named[n] = true
        }
    }
    let at = out.partition_point(|e| e.binding == LOCAL);
    let new = parts
        .iter()
        .enumerate()
        .filter(|(i, p)| p.live() && !named[*i])
        .map(|(i, p)| Entry {
            kind: SECTION,
            section: Place::Part(i),
            value: p.addr,
            ..Default::default()
        });
    out.splice(at..at, new.collect::<Vec<_>>());
}
