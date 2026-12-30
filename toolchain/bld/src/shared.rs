//! Shared objects: ELF gABI chapter 8 (dynamic linking), AMD64 psABI §4.4.1 and §5.2, and
//! AAELF64 2025Q1 §5.7.12. The output is what Breenix's loader reads (libs/ld-breenix):
//! a definition binds inside its object, and every reference to another object is
//! resolved when the object is loaded.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::path::Path;

use bobj::elf::{
    aarch64::*, amd64::*, Elf, Rela, SectionHeader, SHF_ALLOC, SHF_EXECINSTR, SHF_WRITE, SHN_ABS,
    SHN_UNDEF, SHT_DYNSYM, SHT_PROGBITS, SHT_RELA, SHT_STRTAB, STB_GLOBAL, STB_LOCAL, STB_WEAK,
};

use crate::layout::Image;
use crate::object::{add_string, Definition, Global, Link, SectionId, SymbolKey};
use crate::relocate::{aarch64_got, gotpcrel, relocation_error, symbol_key, R_AARCH64_PREL64};
use crate::script::{LoadRole, Script};
use crate::{display, Machine, Result};

pub(crate) const SHT_HASH: u32 = 5;
pub(crate) const SHT_DYNAMIC: u32 = 6;
pub(crate) const PT_DYNAMIC: u32 = 2;
pub(crate) const PT_GNU_RELRO: u32 = 0x6474_e552; // LSB Core 5.0, Table 11-1.

// ELF gABI Table 8.2.
const DT_NEEDED: u64 = 1;
const DT_HASH: u64 = 4;
const DT_STRTAB: u64 = 5;
const DT_SYMTAB: u64 = 6;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const DT_STRSZ: u64 = 10;
const DT_SYMENT: u64 = 11;
const DT_SONAME: u64 = 14;
const DT_INIT_ARRAY: u64 = 25;
const DT_FINI_ARRAY: u64 = 26;
const DT_INIT_ARRAYSZ: u64 = 27;
const DT_FINI_ARRAYSZ: u64 = 28;
const DT_RELACOUNT: u64 = 0x6fff_fff9;

const SYMBOL_SIZE: u64 = 24;
const STUB_SIZE: u64 = 16;

/// The section headers that name another section: its name, and sh_info.
pub(crate) const LINKS: [(&[u8], &[u8], u32); 4] = [
    (b".hash", b".dynsym", 0),
    (b".dynsym", b".dynstr", 1),
    (b".rela.dyn", b".dynsym", 0),
    (b".dynamic", b".dynstr", 0),
];

pub(crate) fn script() -> Result<Script> {
    Script::parse(
        Path::new("bld (shared object)"),
        include_bytes!("shared.ld"),
    )
}

/// A `--version-script` with one anonymous version: the names after `global:`, and `local: *`.
pub(crate) fn exports(path: &Path, bytes: &[u8]) -> Result<HashSet<Box<[u8]>>> {
    let invalid = || format!("{}: unsupported version script", path.display());
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let spaced = text
        .replace('{', " { ")
        .replace('}', " } ")
        .replace(';', " ; ");
    let mut words = spaced.split_whitespace().filter(|&word| word != ";");
    if words.next() != Some("{") {
        return Err(invalid());
    }
    let (mut names, mut global) = (HashSet::new(), true);
    loop {
        match words.next().ok_or_else(invalid)? {
            "global:" => global = true,
            "local:" => global = false,
            "}" if words.next().is_none() => return Ok(names),
            "*" if !global => {}
            name if global && !name.contains(['*', '?', '[', '{', '}', ':', '"']) => {
                names.insert(name.as_bytes().into());
            }
            _ => return Err(invalid()),
        }
    }
}

/// A shared library among the inputs, by the name that the loader looks for.
pub(crate) struct Library {
    name: Vec<u8>,
    symbols: HashSet<Box<[u8]>>,
    as_needed: bool,
}

impl Library {
    pub(crate) fn read(path: &str, bytes: &[u8], as_needed: bool) -> Result<Self> {
        let located = |error: bobj::Error| format!("{path}: {error}");
        let elf = Elf::parse(bytes).map_err(located)?;
        let mut library = Self {
            name: Path::new(path)
                .file_name()
                .unwrap_or_default()
                .as_encoded_bytes()
                .to_vec(),
            symbols: HashSet::new(),
            as_needed,
        };
        for index in 1..elf.section_count() {
            let header = elf.section(index).map_err(located)?;
            if header.kind == SHT_DYNSYM {
                let symbols = elf.symbols(index).map_err(located)?;
                for n in symbols.first_non_local()..symbols.len() {
                    let symbol = symbols.get(n).map_err(located)?;
                    if symbol.section != SHN_UNDEF && matches!(symbol.other & 7, 0 | 3) {
                        library.symbols.insert(symbol.name.into());
                    }
                }
            } else if header.kind == SHT_DYNAMIC {
                let entries = elf
                    .section_data(index)
                    .map_err(located)?
                    .unwrap_or_default();
                let strings = elf.section_data(header.link as usize).map_err(located)?;
                let word = |entry: &[u8], at| {
                    u64::from_le_bytes(entry[at..at + 8].try_into().expect("eight bytes"))
                };
                let soname = entries
                    .chunks_exact(16)
                    .find(|entry| word(entry, 0) == DT_SONAME);
                if let (Some(entry), Some(strings)) = (soname, strings) {
                    library.name = usize::try_from(word(entry, 8))
                        .ok()
                        .and_then(|start| strings.get(start..))
                        .and_then(|name| name.split(|&byte| byte == 0).next())
                        .ok_or_else(|| format!("{path}: invalid SONAME"))?
                        .to_vec();
                }
            }
        }
        Ok(library)
    }
}

#[derive(Default)]
pub(crate) struct Shared {
    soname: Option<Vec<u8>>,
    exports: Option<HashSet<Box<[u8]>>>,
    pub(crate) libraries: Vec<Library>,
    /// The dynamic symbols after the null one: the imports, and then the exports.
    symbols: Vec<Box<[u8]>>,
    imports: BTreeMap<Box<[u8]>, usize>,
    /// The imports that are called, in the order of their stubs.
    stubs: Vec<Box<[u8]>>,
    /// Addresses in data, which the loader fills in.
    addresses: Vec<(SectionId, Rela)>,
    sections: BTreeMap<&'static [u8], SectionId>,
}

impl Shared {
    pub(crate) fn new(soname: Option<&OsStr>, exports: Option<HashSet<Box<[u8]>>>) -> Self {
        Self {
            soname: soname.map(|name| name.as_encoded_bytes().to_vec()),
            exports,
            ..Self::default()
        }
    }

    pub(crate) fn stub_index(&self, name: &[u8]) -> Option<usize> {
        self.stubs.iter().position(|stub| stub.as_ref() == name)
    }
}

enum Need {
    Nothing,
    Address,
    Slot,
    Stub,
    /// A distance, which only a definition in this object has.
    Local,
}

fn need(machine: Machine, kind: u32) -> std::result::Result<Need, &'static str> {
    Ok(match machine {
        Machine::Amd64 => match kind {
            R_NONE => Need::Nothing,
            R_64 => Need::Address,
            R_PLT32 => Need::Stub,
            R_PC32 | R_PC64 => Need::Local,
            _ if gotpcrel(kind) => Need::Slot,
            R_32 | R_32S => return Err("a shared object needs position-independent code"),
            _ => return Err("unsupported relocation in a shared object"),
        },
        Machine::Aarch64 => match kind {
            R_AARCH64_NONE | R_AARCH64_NONE_LEGACY => Need::Nothing,
            R_AARCH64_ABS64 => Need::Address,
            R_AARCH64_CALL26 | R_AARCH64_JUMP26 => Need::Stub,
            _ if aarch64_got(kind) => Need::Slot,
            R_AARCH64_PREL64
            | R_AARCH64_PREL32
            | R_AARCH64_ADR_PREL_PG_HI21
            | R_AARCH64_ADR_PREL_LO21
            | R_AARCH64_ADD_ABS_LO12_NC
            | R_AARCH64_LDST8_ABS_LO12_NC
            | R_AARCH64_LDST16_ABS_LO12_NC
            | R_AARCH64_LDST32_ABS_LO12_NC
            | R_AARCH64_LDST64_ABS_LO12_NC
            | R_AARCH64_LDST128_ABS_LO12_NC
            | R_AARCH64_CONDBR19
            | R_AARCH64_TSTBR14
            | R_AARCH64_LD_PREL_LO19 => Need::Local,
            R_AARCH64_ABS32 => return Err("a shared object needs position-independent code"),
            _ => return Err("unsupported relocation in a shared object"),
        },
    })
}

impl Link {
    fn shared(&self) -> &Shared {
        self.shared.as_ref().expect("a shared link")
    }

    /// The name that a reference has in the other objects, if this one does not define it.
    fn import(&self, object: usize, symbol: u32) -> Option<&[u8]> {
        let symbol = &self.objects[object].symbols[symbol as usize];
        let undefined = symbol.binding != STB_LOCAL
            && self
                .globals
                .get(symbol.name.as_ref())
                .is_none_or(|global| global.definition == Definition::Undefined)
            // The script defines these once the layout is known.
            && !self.script.defines(&symbol.name);
        undefined.then_some(&symbol.name)
    }

    fn loaded(&self, global: &Global) -> bool {
        let object = &self.objects[global.origin.0];
        let section = usize::from(object.symbols[global.origin.1].section);
        object
            .sections
            .get(section)
            .is_none_or(|section| section.eligible())
    }

    /// The definitions that other objects see. They keep their sections.
    pub(crate) fn exported(&self) -> Vec<Box<[u8]>> {
        let exports = self.shared().exports.as_ref();
        let mut names: Vec<_> = self
            .globals
            .iter()
            .filter(|(name, global)| {
                global.definition != Definition::Undefined
                    && matches!(self.visibility(global), 0 | 3)
                    // rustc exports the name of its metadata, which is in no load.
                    && self.loaded(global)
                    && exports.is_none_or(|exports| exports.contains(*name))
            })
            .map(|(name, _)| name.clone())
            .collect();
        names.sort_unstable();
        names
    }

    /// Find what the loader has to supply, and make room for it before the layout.
    pub(crate) fn allocate_shared(&mut self) -> Result<()> {
        let machine = self.machine();
        let (mut imports, mut stubs) = (BTreeSet::new(), BTreeSet::new());
        let mut addresses = Vec::new();
        for (object_id, object) in self.objects.iter().enumerate() {
            for (index, target) in object.sections.iter().enumerate().filter(|(_, s)| s.live) {
                let writable = match target.output {
                    Some((rule, _)) => self.script.rules[rule].load == LoadRole::Data,
                    None => target.header.flags & SHF_WRITE != 0,
                };
                for &table in &target.relocation_tables {
                    for &rela in &object.relocations[table].entries {
                        let error = |reason| relocation_error(object, target, rela, reason);
                        let import = self
                            .import(object_id, rela.symbol)
                            .filter(|_| rela.symbol != 0);
                        let need = need(machine, rela.kind).map_err(error)?;
                        match need {
                            Need::Nothing => continue,
                            Need::Address if !writable => {
                                return Err(error(
                                    "address in a read-only section of a shared object",
                                ))
                            }
                            Need::Address => addresses.push(((object_id, index), rela)),
                            Need::Slot => {}
                            Need::Stub => {
                                if let Some(name) = import {
                                    stubs.insert(Box::<[u8]>::from(name));
                                }
                            }
                            Need::Local if import.is_some() => {
                                return Err(error(
                                    "a shared object needs position-independent code",
                                ))
                            }
                            Need::Local => {}
                        }
                        if let Some(name) = import {
                            imports.insert(Box::<[u8]>::from(name));
                        }
                    }
                }
            }
        }
        for name in &stubs {
            let next = self.got_slots.len();
            self.got_slots
                .entry(SymbolKey::Global(name.clone()))
                .or_insert(next);
        }
        let relocations = (addresses.len() + self.got_slots.len()) as u64;

        let exports = self.exported();
        let shared = self.shared.as_mut().expect("a shared link");
        shared.stubs = stubs.into_iter().collect();
        shared.addresses = addresses;
        shared.symbols = imports.into_iter().chain(exports).collect();
        shared.imports = shared.symbols.iter().cloned().zip(1..).collect();
        shared.libraries.retain(|library| {
            !library.as_needed
                || shared
                    .symbols
                    .iter()
                    .any(|name| library.symbols.contains(name))
        });
        let mut seen = HashSet::new();
        shared
            .libraries
            .retain(|library| seen.insert(library.name.clone()));
        let strings = 1
            + shared
                .symbols
                .iter()
                .map(|name| name.len() + 1)
                .sum::<usize>()
            + shared
                .libraries
                .iter()
                .map(|library| library.name.len() + 1)
                .sum::<usize>()
            + shared.soname.as_ref().map_or(0, |name| name.len() + 1);
        let symbols = shared.symbols.len() as u64;
        let tags = 13 + shared.libraries.len() + 1;
        let stubs = shared.stubs.len() as u64;
        let read = SHF_ALLOC;
        for (name, kind, flags, size, entry_size) in [
            (
                &b".plt"[..],
                SHT_PROGBITS,
                read | SHF_EXECINSTR,
                stubs * STUB_SIZE,
                0,
            ),
            (b".hash", SHT_HASH, read, (3 + 2 * symbols + 1) * 4, 4),
            (
                b".dynsym",
                SHT_DYNSYM,
                read,
                (symbols + 1) * SYMBOL_SIZE,
                SYMBOL_SIZE,
            ),
            (b".dynstr", SHT_STRTAB, read, strings as u64, 0),
            (
                b".rela.dyn",
                SHT_RELA,
                read,
                relocations * Rela::SIZE as u64,
                Rela::SIZE as u64,
            ),
            (
                b".dynamic",
                SHT_DYNAMIC,
                read | SHF_WRITE,
                tags as u64 * 16,
                16,
            ),
        ] {
            if size == 0 {
                continue;
            }
            let alignment = if name == b".plt" { STUB_SIZE } else { 8 };
            let id = self.add_synthetic(
                "bld (dynamic linking)",
                name,
                SectionHeader {
                    kind,
                    flags,
                    size,
                    entry_size,
                    alignment,
                    ..SectionHeader::default()
                },
            );
            self.objects[id.0].sections[id.1].replacement_data = Some(vec![0; size as usize]);
            self.shared
                .as_mut()
                .expect("a shared link")
                .sections
                .insert(name, id);
        }
        Ok(())
    }

    pub(crate) fn stub_address(&self, name: &[u8]) -> Option<u64> {
        let shared = self.shared.as_ref()?;
        let index = shared.stub_index(name)? as u64;
        Some(
            self.section(*shared.sections.get(&b".plt"[..])?)
                .output_offset
                + index * STUB_SIZE,
        )
    }

    /// Fill in the sections of `allocate_shared`, once every address is known.
    pub(crate) fn write_shared(&self, image: &mut Image) -> Result<()> {
        let shared = self.shared();
        let machine = self.machine();
        let address = |name: &[u8]| {
            shared
                .sections
                .get(name)
                .map_or(0, |&id| self.section(id).output_offset)
        };
        let put = |image: &mut Image, at: u64, bytes: &[u8]| {
            image.bytes[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
        };
        let mut slots = vec![None; self.got_slots.len()];
        for (key, &slot) in &self.got_slots {
            slots[slot] = Some(key);
        }
        let got = self.got.map_or(0, |id| self.section(id).output_offset);

        for (index, name) in shared.stubs.iter().enumerate() {
            let at = address(b".plt") + index as u64 * STUB_SIZE;
            let slot = got + self.got_slots[&SymbolKey::Global(name.clone())] as u64 * 8;
            put(image, at, &stub(machine, at, slot)?);
        }

        let (relative, glob_dat, symbolic) = match machine {
            Machine::Amd64 => (8, 6, R_64),
            Machine::Aarch64 => (1027, 1025, R_AARCH64_ABS64),
        };
        let value = |image: &Image, at: u64| {
            let field = &image.bytes[at as usize..at as usize + 8];
            i64::from_le_bytes(field.try_into().expect("eight bytes"))
        };
        let (mut near, mut far) = (Vec::new(), Vec::new());
        for (slot, key) in slots.into_iter().enumerate() {
            let offset = got + slot as u64 * 8;
            let import = match key.expect("every slot has a key") {
                SymbolKey::Global(name)
                    if self
                        .globals
                        .get(name)
                        .is_none_or(|g| g.definition == Definition::Undefined) =>
                {
                    Some(shared.imports[name])
                }
                _ => None,
            };
            match import {
                Some(symbol) => far.push(Rela {
                    offset,
                    kind: glob_dat,
                    symbol: symbol as u32,
                    addend: 0,
                }),
                None => near.push(Rela {
                    offset,
                    kind: relative,
                    symbol: 0,
                    addend: value(image, offset),
                }),
            }
        }
        for &((object, section), rela) in &shared.addresses {
            let offset = self.section((object, section)).output_offset + rela.offset;
            match self
                .import(object, rela.symbol)
                .filter(|_| rela.symbol != 0)
            {
                Some(name) => far.push(Rela {
                    offset,
                    kind: symbolic,
                    symbol: shared.imports[name] as u32,
                    addend: rela.addend,
                }),
                None => near.push(Rela {
                    offset,
                    kind: relative,
                    symbol: 0,
                    addend: value(image, offset),
                }),
            }
        }
        near.sort_unstable_by_key(|rela| rela.offset);
        far.sort_unstable_by_key(|rela| rela.offset);
        let relative_count = near.len() as u64;
        near.append(&mut far);
        for (index, rela) in near.iter().enumerate() {
            put(
                image,
                address(b".rela.dyn") + (index * Rela::SIZE) as u64,
                &rela.to_bytes(),
            );
        }

        let mut strings = vec![0];
        let mut tags = Vec::new();
        for library in &shared.libraries {
            tags.push((
                DT_NEEDED,
                u64::from(add_string(&mut strings, &library.name)?),
            ));
        }
        if let Some(name) = &shared.soname {
            tags.push((DT_SONAME, u64::from(add_string(&mut strings, name)?)));
        }
        let buckets = shared.symbols.len().max(1);
        let mut heads = vec![0u32; buckets];
        let mut chains = vec![0u32; shared.symbols.len() + 1];
        for (index, name) in shared.symbols.iter().enumerate() {
            let index = index + 1;
            let mut symbol = [0; SYMBOL_SIZE as usize];
            symbol[..4].copy_from_slice(&add_string(&mut strings, name)?.to_le_bytes());
            let defined = self
                .globals
                .get(name)
                .filter(|g| g.definition != Definition::Undefined);
            if let Some(global) = defined {
                let (address, size, section) = self.placed(global).ok_or_else(|| {
                    format!("bld: {}: exported symbol has no address", display(name))
                })?;
                let origin = &self.objects[global.origin.0].symbols[global.origin.1];
                symbol[4] = origin.binding << 4 | origin.kind;
                symbol[5] = self.visibility(global);
                symbol[6..8].copy_from_slice(&image.section_index(section).to_le_bytes());
                symbol[8..16].copy_from_slice(&address.to_le_bytes());
                symbol[16..24].copy_from_slice(&size.to_le_bytes());
            } else {
                let strong = self.globals.get(name).is_some_and(|global| global.required);
                symbol[4] = if strong { STB_GLOBAL } else { STB_WEAK } << 4;
            }
            put(
                image,
                address(b".dynsym") + index as u64 * SYMBOL_SIZE,
                &symbol,
            );
            // ELF gABI §8.6: the hash table's buckets start chains of symbol indexes.
            let bucket = hash(name) as usize % buckets;
            chains[index] = std::mem::replace(&mut heads[bucket], index as u32);
        }
        put(image, address(b".dynstr"), &strings);
        let table: Vec<u8> = [buckets as u32, chains.len() as u32]
            .into_iter()
            .chain(heads)
            .chain(chains)
            .flat_map(u32::to_le_bytes)
            .collect();
        put(image, address(b".hash"), &table);

        tags.extend([
            (DT_HASH, address(b".hash")),
            (DT_STRTAB, address(b".dynstr")),
            (DT_SYMTAB, address(b".dynsym")),
            (DT_STRSZ, strings.len() as u64),
            (DT_SYMENT, SYMBOL_SIZE),
        ]);
        if !near.is_empty() {
            tags.extend([
                (DT_RELA, address(b".rela.dyn")),
                (DT_RELASZ, (near.len() * Rela::SIZE) as u64),
                (DT_RELAENT, Rela::SIZE as u64),
                (DT_RELACOUNT, relative_count),
            ]);
        }
        for (name, start, size) in [
            (&b".init_array"[..], DT_INIT_ARRAY, DT_INIT_ARRAYSZ),
            (b".fini_array", DT_FINI_ARRAY, DT_FINI_ARRAYSZ),
        ] {
            if let Some(header) = image.output(self, name) {
                tags.extend([(start, header.address), (size, header.size)]);
            }
        }
        // The rest of the table is DT_NULL.
        for (index, (tag, value)) in tags.into_iter().enumerate() {
            let at = address(b".dynamic") + index as u64 * 16;
            put(image, at, &tag.to_le_bytes());
            put(image, at + 8, &value.to_le_bytes());
        }
        Ok(())
    }

    /// Refuse an address that does not move with the object.
    pub(crate) fn check_absolute(&self) -> Result<()> {
        for &((object, section), rela) in &self.shared().addresses {
            let (owner, symbol) = match symbol_key(
                object,
                rela.symbol,
                &self.objects[object].symbols[rela.symbol as usize],
            ) {
                SymbolKey::Global(name) => match self.globals.get(&name) {
                    Some(global) if global.definition != Definition::Undefined => global.origin,
                    _ => continue,
                },
                SymbolKey::Local(..) => (object, rela.symbol as usize),
            };
            if self.objects[owner].symbols[symbol].section == SHN_ABS
                && self.objects[owner].is_input()
            {
                return Err(relocation_error(
                    &self.objects[object],
                    self.section((object, section)),
                    rela,
                    "absolute symbol in a shared object",
                ));
            }
        }
        Ok(())
    }
}

fn hash(name: &[u8]) -> u32 {
    // ELF gABI Figure 8.10.
    name.iter().fold(0u32, |hash, &byte| {
        let hash = (hash << 4).wrapping_add(byte.into());
        let high = hash & 0xf000_0000;
        (hash ^ (high >> 24)) & !high
    })
}

/// Jump to the address in a GOT slot.
fn stub(machine: Machine, at: u64, slot: u64) -> Result<[u8; STUB_SIZE as usize]> {
    let far = || "bld: shared object is too large for its call stubs".to_string();
    let mut code = [0xcc; STUB_SIZE as usize]; // INT3.
    match machine {
        Machine::Amd64 => {
            // JMP [RIP + disp32].
            let distance = i32::try_from(slot as i64 - (at as i64 + 6)).map_err(|_| far())?;
            code[..2].copy_from_slice(&[0xff, 0x25]);
            code[2..6].copy_from_slice(&distance.to_le_bytes());
        }
        Machine::Aarch64 => {
            // Arm ARM DDI 0487 C6.2.13, C6.2.193, and C6.2.46; AAPCS64 §6.1.1 gives x16 and x17.
            let pages = (slot >> 12) as i64 - (at >> 12) as i64;
            if !(-(1 << 20)..1 << 20).contains(&pages) {
                return Err(far());
            }
            let pages = pages as u32 & 0x1f_ffff;
            let words = [
                0x9000_0010 | (pages & 3) << 29 | (pages >> 2) << 5, // ADRP x16, slot page
                0xf940_0211 | ((slot & 0xfff) as u32 >> 3) << 10,    // LDR x17, [x16, #lo12]
                0xd61f_0220,                                         // BR x17
                0xd420_0000,                                         // BRK
            ];
            for (field, word) in code.chunks_exact_mut(4).zip(words) {
                field.copy_from_slice(&word.to_le_bytes());
            }
        }
    }
    Ok(code)
}
