//! Shared objects: ELF gABI chapter 8 (dynamic linking), AMD64 psABI §4.4.1 and §5.2, and
//! AAELF64 2025Q1 §5.7.12. The output is what Breenix's loader reads (libs/ld-breenix):
//! a definition binds inside its object, and every reference to another object is
//! resolved when the object is loaded.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::Path;

use bobj::elf::{
    aarch64::*, amd64::*, Elf, Rela, SectionHeader, SHF_ALLOC, SHF_EXECINSTR, SHF_WRITE, SHN_ABS,
    SHN_UNDEF, SHT_DYNSYM, SHT_PROGBITS, SHT_RELA, SHT_STRTAB, STB_GLOBAL, STB_LOCAL, STB_WEAK,
    STT_OBJECT, STT_TLS,
};

use crate::layout::Image;
use crate::object::{add_string, Definition, Global, Link, SectionId, SymbolKey};
use crate::relocate::{
    aarch64_got, gotpcrel, relocation_error, EHDR_START, R_AARCH64_PREL64, STT_GNU_IFUNC,
};
use crate::script::{LoadRole, Value};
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
const STT_COMMON: u8 = 5; // ELF gABI Table 5.6.
                          // DT_NEEDED and DT_SONAME are beside these.
const FIXED_TAGS: usize = 5;
const RELOCATION_TAGS: usize = 4;
const ARRAYS: [(&[u8], u64, u64); 2] = [
    (b".init_array", DT_INIT_ARRAY, DT_INIT_ARRAYSZ),
    (b".fini_array", DT_FINI_ARRAY, DT_FINI_ARRAYSZ),
];

/// The section headers that name another section: its name, and sh_info.
pub(crate) const LINKS: [(&[u8], &[u8], u32); 4] = [
    (b".hash", b".dynsym", 0),
    (b".dynsym", b".dynstr", 1),
    (b".rela.dyn", b".dynsym", 0),
    (b".dynamic", b".dynstr", 0),
];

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
    let (mut names, mut global, mut others) = (HashSet::new(), true, true);
    loop {
        match words.next().ok_or_else(invalid)? {
            "global:" => global = true,
            "local:" => global = false,
            // Without `local: *`, the names that it does not list stay global.
            "}" if !others && words.next().is_none() => return Ok(names),
            "*" if !global => others = false,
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
    pub(crate) symbols: HashSet<Box<[u8]>>,
}

impl Library {
    pub(crate) fn read(path: &str, bytes: &[u8]) -> Result<Self> {
        let located = |error: bobj::Error| format!("{path}: {error}");
        let elf = Elf::parse(bytes).map_err(located)?;
        let mut library = Self {
            name: Path::new(path)
                .file_name()
                .unwrap_or_default()
                .as_encoded_bytes()
                .to_vec(),
            symbols: HashSet::new(),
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
    imports: HashMap<Box<[u8]>, usize>,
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
    Branch,
    /// A distance, which only a definition in this object has.
    Distance,
}

/// What a reference in a shared object stands for.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Meaning {
    /// What the loader finds in the other objects.
    Import,
    /// An address in this object, which moves with it.
    Inside,
    /// A value that stays: an absolute symbol, or the symbol of index zero.
    Fixed,
    /// A weak reference without a definition that may not leave this object. It is zero.
    Missing,
}

fn need(machine: Machine, kind: u32) -> std::result::Result<Need, &'static str> {
    Ok(match machine {
        Machine::Amd64 => match kind {
            R_NONE => Need::Nothing,
            R_64 => Need::Address,
            R_PLT32 => Need::Branch,
            R_PC32 | R_PC64 => Need::Distance,
            _ if gotpcrel(kind) => Need::Slot,
            R_32 | R_32S => return Err("a shared object needs position-independent code"),
            _ => return Err("unsupported relocation in a shared object"),
        },
        Machine::Aarch64 => match kind {
            R_AARCH64_NONE | R_AARCH64_NONE_LEGACY => Need::Nothing,
            R_AARCH64_ABS64 => Need::Address,
            R_AARCH64_CALL26 | R_AARCH64_JUMP26 => Need::Branch,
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
            | R_AARCH64_LD_PREL_LO19 => Need::Distance,
            R_AARCH64_ABS32 => return Err("a shared object needs position-independent code"),
            _ => return Err("unsupported relocation in a shared object"),
        },
    })
}

impl Link {
    fn shared(&self) -> &Shared {
        self.shared.as_ref().expect("a shared link")
    }

    fn meaning(&self, object: usize, index: u32) -> std::result::Result<Meaning, &'static str> {
        let symbol = &self.objects[object].symbols[index as usize];
        if index == 0 {
            Ok(Meaning::Fixed) // gABI §6.1: STN_UNDEF.
        } else if symbol.binding == STB_LOCAL {
            Ok(self.defined(object, index as usize))
        } else {
            self.named(&symbol.name)
        }
    }

    fn named(&self, name: &[u8]) -> std::result::Result<Meaning, &'static str> {
        let global = &self.globals[name];
        match global.definition {
            Definition::Weak | Definition::Strong => {
                Ok(self.defined(global.origin.0, global.origin.1))
            }
            Definition::Common => Ok(Meaning::Inside),
            // The script defines its symbols once the layout is known.
            Definition::Undefined if self.script_number(name) => Ok(Meaning::Fixed),
            Definition::Undefined if name == EHDR_START || self.script.defines(name) => {
                Ok(Meaning::Inside)
            }
            Definition::Undefined if !global.stays() => Ok(Meaning::Import),
            Definition::Undefined if global.required => {
                Err("undefined symbol, which its visibility keeps in this object")
            }
            Definition::Undefined => Ok(Meaning::Missing),
        }
    }

    fn defined(&self, object: usize, index: usize) -> Meaning {
        let object = &self.objects[object];
        let symbol = &object.symbols[index];
        // Most symbols of the script are addresses too.
        if symbol.section == SHN_ABS && (object.is_input() || self.script_number(&symbol.name)) {
            Meaning::Fixed
        } else {
            Meaning::Inside
        }
    }

    /// Whether the script gives `name` a plain number: `.got` has an address only if there is one.
    /// `allocate_shared` asks once each slot of the GOT is known.
    fn script_number(&self, name: &[u8]) -> bool {
        match self.script.value(name) {
            Some(Value::Number(_)) => true,
            Some(Value::SizedAddress { sized, .. }) => {
                let slots = sized == b".got" && !self.got_slots.is_empty();
                !slots
                    && !self
                        .objects
                        .iter()
                        .flat_map(|object| &object.sections)
                        .any(|section| {
                            section.live
                                && section.header.size != 0
                                && section
                                    .output
                                    .is_some_and(|(rule, _)| self.script.rules[rule].name == *sized)
                        })
            }
            Some(Value::Dot | Value::Symbol(_)) | None => false,
        }
    }

    /// The functions that are called through a stub: those of other objects, and on x86-64 the
    /// missing ones, whose stub jumps to zero.
    fn called(&self) -> BTreeSet<Box<[u8]>> {
        let machine = self.machine();
        let mut names = BTreeSet::new();
        for (object_id, object) in self.objects.iter().enumerate() {
            for target in object.sections.iter().filter(|section| section.live) {
                for &table in &target.relocation_tables {
                    for rela in &object.relocations[table].entries {
                        if !matches!(need(machine, rela.kind), Ok(Need::Branch)) {
                            continue;
                        }
                        let stub = match self.meaning(object_id, rela.symbol) {
                            Ok(Meaning::Import) => true,
                            Ok(Meaning::Missing) => machine == Machine::Amd64,
                            _ => false,
                        };
                        if stub {
                            names.insert(object.symbols[rela.symbol as usize].name.clone());
                        }
                    }
                }
            }
        }
        names
    }

    fn slot_meaning(&self, key: &SymbolKey) -> std::result::Result<Meaning, &'static str> {
        match key {
            SymbolKey::Global(name) => self.named(name),
            &SymbolKey::Local(object, index) => self.meaning(object, index),
        }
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
    pub(crate) fn allocate_shared(&mut self, all_defined: bool) -> Result<()> {
        let machine = self.machine();
        let stubs = self.called();
        for name in &stubs {
            let next = self.got_slots.len();
            self.got_slots
                .entry(SymbolKey::Global(name.clone()))
                .or_insert(next);
        }
        let mut imports = BTreeSet::new();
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
                        let need = need(machine, rela.kind).map_err(error)?;
                        if matches!(need, Need::Nothing) {
                            continue;
                        }
                        let symbol = &object.symbols[rela.symbol as usize];
                        let meaning = self.meaning(object_id, rela.symbol).map_err(error)?;
                        let import = meaning == Meaning::Import;
                        if import && symbol.kind == STT_TLS {
                            return Err(error("thread-local variable of another object"));
                        }
                        match need {
                            Need::Address if import || meaning == Meaning::Inside => {
                                if !writable {
                                    return Err(error(
                                        "address in a read-only section of a shared object",
                                    ));
                                }
                                addresses.push(((object_id, index), rela));
                            }
                            // Each call goes to the start of the stub, and x86-64 counts from the
                            // end of the field.
                            Need::Branch if import || meaning == Meaning::Missing => {
                                let start = match machine {
                                    Machine::Amd64 => -4,
                                    Machine::Aarch64 => 0,
                                };
                                if rela.addend != start && target.header.flags & SHF_EXECINSTR != 0
                                {
                                    return Err(error(
                                        "call into the middle of a function of another object",
                                    ));
                                }
                            }
                            Need::Distance if import => {
                                return Err(error(
                                    "a shared object needs position-independent code",
                                ))
                            }
                            Need::Branch | Need::Distance if meaning != Meaning::Inside => {
                                return Err(error(
                                    "distance from a shared object to an address that does not move",
                                ))
                            }
                            _ => {}
                        }
                        if import {
                            imports.insert(symbol.name.clone());
                        }
                    }
                }
            }
        }
        let mut relocations = addresses.len() as u64;
        for key in self.got_slots.keys() {
            let meaning = self.slot_meaning(key)?;
            relocations += u64::from(matches!(meaning, Meaning::Import | Meaning::Inside));
        }
        let arrays = ARRAYS
            .iter()
            .filter(|(name, ..)| {
                self.objects
                    .iter()
                    .flat_map(|object| &object.sections)
                    .filter_map(|section| section.output.filter(|_| section.live))
                    .any(|(rule, _)| self.script.rules[rule].name == *name)
            })
            .count();

        let exports = self.exported();
        if let Some(wanted) = self.shared().exports.as_ref().filter(|_| all_defined) {
            let missing = wanted.iter().find(|&name| {
                self.globals
                    .get(name)
                    .is_none_or(|global| global.definition == Definition::Undefined)
            });
            if let Some(name) = missing {
                return Err(format!(
                    "bld: {}: undefined symbol in the version script",
                    display(name)
                ));
            }
        }
        for name in imports.iter().chain(&exports) {
            if name.contains(&b'@') {
                return Err(format!(
                    "bld: {}: symbol versions are unsupported",
                    display(name)
                ));
            }
        }
        let shared = self.shared.as_mut().expect("a shared link");
        shared.stubs = stubs.into_iter().collect();
        shared.addresses = addresses;
        shared.symbols = imports.into_iter().chain(exports).collect();
        shared.imports = shared.symbols.iter().cloned().zip(1..).collect();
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
        // The last entry is DT_NULL.
        let tags = FIXED_TAGS
            + if relocations == 0 { 0 } else { RELOCATION_TAGS }
            + 2 * arrays
            + usize::from(shared.soname.is_some())
            + shared.libraries.len()
            + 1;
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
            let key = key.expect("every slot has a key");
            match (self.slot_meaning(key)?, key) {
                (Meaning::Import, SymbolKey::Global(name)) => far.push(Rela {
                    offset,
                    kind: glob_dat,
                    symbol: shared.imports[name] as u32,
                    addend: 0,
                }),
                (Meaning::Inside, _) => near.push(Rela {
                    offset,
                    kind: relative,
                    symbol: 0,
                    addend: value(image, offset),
                }),
                _ => {}
            }
        }
        for &((object, section), rela) in &shared.addresses {
            let offset = self.section((object, section)).output_offset + rela.offset;
            if self.meaning(object, rela.symbol)? == Meaning::Import {
                let name = &self.objects[object].symbols[rela.symbol as usize].name;
                far.push(Rela {
                    offset,
                    kind: symbolic,
                    symbol: shared.imports[name] as u32,
                    addend: rela.addend,
                });
            } else {
                near.push(Rela {
                    offset,
                    kind: relative,
                    symbol: 0,
                    addend: value(image, offset),
                });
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
                let error = |reason| format!("bld: {}: exported {reason}", display(name));
                let origin = &self.objects[global.origin.0].symbols[global.origin.1];
                let (value, size, section) = if origin.section == SHN_ABS {
                    (origin.value, origin.size, SHN_ABS)
                } else {
                    let (address, size, section) = self
                        .placed(global)
                        .ok_or_else(|| error("symbol has no address"))?;
                    // gABI §5.6: the value of a thread-local symbol is its offset in the template.
                    let base = match image.tls_base() {
                        Some(base) if origin.kind == STT_TLS => base,
                        _ => 0,
                    };
                    (address - base, size, image.section_index(section))
                };
                let kind = match origin.kind {
                    STT_GNU_IFUNC => return Err(error("indirect function is unsupported")),
                    STT_COMMON => STT_OBJECT, // It has its place now.
                    kind => kind,
                };
                symbol[4] = origin.binding << 4 | kind;
                symbol[5] = self.visibility(global);
                symbol[6..8].copy_from_slice(&section.to_le_bytes());
                symbol[8..16].copy_from_slice(&value.to_le_bytes());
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
        for (name, start, size) in ARRAYS {
            if let Some(header) = image.output(self, name) {
                tags.extend([(start, header.address), (size, header.size)]);
            }
        }
        let room = self.section(shared.sections[&b".dynamic"[..]]).header.size / 16;
        assert_eq!(tags.len() as u64 + 1, room, "DT_NULL has the last entry");
        for (index, (tag, value)) in tags.into_iter().enumerate() {
            let at = address(b".dynamic") + index as u64 * 16;
            put(image, at, &tag.to_le_bytes());
            put(image, at + 8, &value.to_le_bytes());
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
