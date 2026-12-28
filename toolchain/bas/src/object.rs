//! Section, symbol and fixup bookkeeping. ELF gABI chapters 3–6 and
//! System V AMD64 psABI Table 4.9 and AAELF64 §§5.6.5, 5.7.6.
//! bobj writes and lays out the ELF records.

use std::collections::{btree_map::Entry, BTreeMap};

use bobj::elf::aarch64::EM_AARCH64;
use bobj::elf::amd64::{R_64, R_GOTPCREL, R_PC32, R_PLT32, R_TPOFF32};
use bobj::elf::{
    write_rel, RelSection, RelSymbol, Rela, EM_X86_64, SHF_ALLOC, SHF_EXECINSTR, SHF_TLS,
    SHF_WRITE, SHN_UNDEF, SHT_NOBITS, SHT_PROGBITS, STB_GLOBAL, STB_LOCAL, STB_WEAK,
    STT_NOTYPE, STT_OBJECT, STT_TLS,
};

use crate::aarch64::Relocation;
use crate::{Location, Result, Target};

const SECTIONS: &[(&str, u32, u64)] = &[
    (".text", SHT_PROGBITS, SHF_ALLOC | SHF_EXECINSTR),
    (".data", SHT_PROGBITS, SHF_ALLOC | SHF_WRITE),
    (".rodata", SHT_PROGBITS, SHF_ALLOC),
    (".bss", SHT_NOBITS, SHF_ALLOC | SHF_WRITE),
    (".tdata", SHT_PROGBITS, SHF_ALLOC | SHF_WRITE | SHF_TLS),
    (".tbss", SHT_NOBITS, SHF_ALLOC | SHF_WRITE | SHF_TLS),
];

struct Section {
    name: String,
    kind: u32,
    flags: u64,
    alignment: u64,
    size: u64,
    bytes: Vec<u8>,
    relocations: Vec<Rela>,
    literal_loads: Vec<LiteralLoad>,
}

impl Section {
    fn new((name, kind, flags): (&str, u32, u64)) -> Self {
        Self {
            name: name.into(),
            kind,
            flags,
            alignment: 1,
            size: 0,
            bytes: Vec::new(),
            relocations: Vec::new(),
            literal_loads: Vec::new(),
        }
    }
}

pub(crate) struct Symbol {
    name: String,
    section: u16,
    value: u64,
    pub(crate) kind: u8,
    pub(crate) binding: u8,
    pub(crate) visibility: u8,
    alias: Option<(usize, Location)>,
    pub(crate) size: u64,
    pub(crate) size_at: Option<Location>,
    first_use: Location,
}

struct Reference {
    symbol: usize,
    section: usize,
    field: usize,
    kind: ReferenceKind,
    addend: i64,
    at: Location,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum LiteralValue {
    Constant(u64),
    Symbol { symbol: usize, addend: i64 },
}

struct LiteralLoad {
    instruction: usize,
    value: LiteralValue,
    at: Location,
}

#[derive(Clone, Copy)]
enum ReferenceKind {
    X86 { kind: u32, next_ip: usize },
    Aarch64(Relocation),
}

#[derive(Clone, Copy)]
pub(crate) enum Endpoint {
    Here,
    Symbol(usize),
}

#[derive(Clone, Copy)]
pub(crate) struct LabelDifference {
    pub(crate) end: Endpoint,
    pub(crate) start: Endpoint,
    pub(crate) addend: i64,
}

struct ConstantField {
    difference: LabelDifference,
    section: usize,
    offset: usize,
    width: usize,
    signed: bool,
    at: Location,
}

struct SizeExpression {
    symbol: usize,
    end: Endpoint,
    start: Endpoint,
    here: (u16, u64),
    at: Location,
}

pub(crate) struct Object {
    pub(crate) target: Target,
    sections: Vec<Section>,
    current: usize,
    symbol_ids: BTreeMap<String, usize>,
    pub(crate) symbols: Vec<Symbol>,
    references: Vec<Reference>,
    mappings: Vec<(usize, u64, &'static [u8])>,
    sizes: Vec<SizeExpression>,
    constants: Vec<ConstantField>,
    last_output_at: Location,
}

impl Object {
    pub(crate) fn new(target: Target) -> Self {
        let mut text = Section::new(SECTIONS[0]);
        if target == Target::Aarch64 {
            // An A64 instruction is four bytes, even in a default .text
            // section where this translation unit emits no instructions.
            text.alignment = 4;
        }
        Self {
            target,
            sections: vec![text],
            current: 0,
            symbol_ids: BTreeMap::new(),
            symbols: Vec::new(),
            references: Vec::new(),
            mappings: Vec::new(),
            sizes: Vec::new(),
            constants: Vec::new(),
            last_output_at: Location { line: 1, column: 1 },
        }
    }

    pub(crate) fn select_section(
        &mut self,
        name: &str,
        attributes: Option<(u32, u64)>,
        at: Location,
    ) -> Result<()> {
        self.current = if let Some(index) = self.sections.iter().position(|s| s.name == name) {
            let section = &self.sections[index];
            if attributes.is_some_and(|pair| pair != (section.kind, section.flags)) {
                return Err(at.error("conflicting section attributes"));
            }
            index
        } else {
            let descriptor = attributes
                .map(|(kind, flags)| (name, kind, flags))
                .or_else(|| SECTIONS.iter().find(|entry| entry.0 == name).copied())
                .or_else(|| {
                    (name.starts_with(".text.")
                        && name.len() > ".text.".len())
                    .then_some((name, SHT_PROGBITS, SHF_ALLOC | SHF_EXECINSTR))
                })
                .or_else(|| {
                    (self.target == Target::Aarch64 && name.starts_with(".bss."))
                        .then_some((name, SHT_NOBITS, SHF_ALLOC | SHF_WRITE))
                })
                .ok_or_else(|| at.error("unsupported section"))?;
            let index = self.sections.len();
            if index >= usize::from(bobj::elf::SHN_LORESERVE) - 1 {
                return Err(at.error("too many sections"));
            }
            self.sections.push(Section::new(descriptor));
            index
        };
        Ok(())
    }

    pub(crate) fn in_text(&self) -> bool {
        self.sections[self.current].flags & SHF_EXECINSTR != 0
    }

    pub(crate) fn in_progbits(&self) -> bool {
        self.sections[self.current].kind == SHT_PROGBITS
    }

    pub(crate) fn symbol(&mut self, name: &str, at: Location) -> usize {
        if let Some(&index) = self.symbol_ids.get(name) {
            return index;
        }
        let index = self.symbols.len();
        self.symbol_ids.insert(name.into(), index);
        self.symbols.push(Symbol {
            name: name.into(),
            section: SHN_UNDEF,
            value: 0,
            kind: STT_NOTYPE,
            binding: STB_LOCAL,
            visibility: 0,
            alias: None,
            size: 0,
            size_at: None,
            first_use: at,
        });
        index
    }

    /// The type of a symbol. An object in a thread-local section is `STT_TLS`
    /// (gABI §5.3), as GNU as makes it, whether `.type` or the label comes first.
    pub(crate) fn set_kind(&mut self, index: usize, kind: u8) {
        let symbol = &mut self.symbols[index];
        let thread_local = symbol.section != SHN_UNDEF
            && self.sections[usize::from(symbol.section) - 1].flags & SHF_TLS != 0;
        symbol.kind = match kind {
            STT_NOTYPE | STT_OBJECT if thread_local => STT_TLS,
            _ => kind,
        };
    }

    pub(crate) fn define_label(&mut self, index: usize, at: Location) -> Result<()> {
        let symbol = &mut self.symbols[index];
        if symbol.section != SHN_UNDEF || symbol.alias.is_some() {
            return Err(at.error("duplicate label"));
        }
        let section = &self.sections[self.current];
        symbol.section = self.current as u16 + 1;
        symbol.value = section.size;
        let kind = symbol.kind;
        self.set_kind(index, kind);
        Ok(())
    }

    pub(crate) fn define_alias(&mut self, index: usize, target: usize, at: Location) -> Result<()> {
        let symbol = &mut self.symbols[index];
        if symbol.section != SHN_UNDEF || symbol.alias.is_some() {
            return Err(at.error("duplicate label"));
        }
        symbol.alias = Some((target, at));
        Ok(())
    }

    fn resolve_aliases(&mut self) -> Result<()> {
        let mut chain = Vec::new();
        for start in 0..self.symbols.len() {
            let Some((_, at)) = self.symbols[start].alias else {
                continue;
            };
            let mut current = start;
            // Consuming links keeps each alias linear in the number of
            // symbols. An undefined terminal is either missing or cyclic.
            while let Some((target, _)) = self.symbols[current].alias.take() {
                chain.push(current);
                current = target;
            }
            let target = &self.symbols[current];
            if target.section == SHN_UNDEF {
                return Err(at.error("alias requires a defined target and must not form a cycle"));
            }
            let (section, value, size, kind) = (target.section, target.value, target.size, target.kind);
            for index in chain.drain(..) {
                let alias = &mut self.symbols[index];
                alias.section = section;
                alias.value = value;
                alias.size = size;
                alias.kind = kind;
            }
        }
        Ok(())
    }

    pub(crate) fn fill(&mut self, at: Location, count: u64, byte: u8) -> Result<()> {
        if count != 0 {
            self.map_aarch64(b"$d");
        }
        let section = &mut self.sections[self.current];
        let end = section
            .size
            .checked_add(count)
            .ok_or_else(|| at.error("section size out of range"))?;
        if count == 0 {
            return Ok(());
        }
        if section.kind == SHT_NOBITS {
            if byte != 0 {
                return Err(at.error("nonzero data in a NOBITS section"));
            }
        } else {
            let count =
                usize::try_from(count).map_err(|_| at.error("section size out of range"))?;
            section
                .bytes
                .try_reserve(count)
                .map_err(|_| at.error("cannot allocate section contents"))?;
            section.bytes.resize(section.bytes.len() + count, byte);
        }
        section.size = end;
        self.last_output_at = at;
        Ok(())
    }

    pub(crate) fn emit_bytes(&mut self, at: Location, bytes: &[u8]) -> Result<()> {
        if !bytes.is_empty() {
            self.map_aarch64(b"$d");
        }
        self.append_bytes(at, bytes)
    }

    fn append_bytes(&mut self, at: Location, bytes: &[u8]) -> Result<()> {
        let section = &mut self.sections[self.current];
        if section.kind == SHT_NOBITS {
            let fill = bytes.iter().copied().find(|&byte| byte != 0).unwrap_or(0);
            return self.fill(at, bytes.len() as u64, fill);
        }
        section
            .bytes
            .try_reserve(bytes.len())
            .map_err(|_| at.error("cannot allocate section contents"))?;
        section.bytes.extend_from_slice(bytes);
        section.size = section.bytes.len() as u64;
        self.last_output_at = at;
        Ok(())
    }

    pub(crate) fn default_fill(&self) -> u8 {
        if self.target == Target::X86_64 && self.in_text() {
            0x90
        } else {
            0
        }
    }

    fn map_aarch64(&mut self, name: &'static [u8]) {
        if self.target == Target::Aarch64
            && self
                .mappings
                .iter()
                .rev()
                .find(|&&(section, _, _)| section == self.current)
                .is_none_or(|&(_, _, previous)| previous != name)
        {
            self.mappings
                .push((self.current, self.sections[self.current].size, name));
        }
    }

    pub(crate) fn emit_aarch64(&mut self, at: Location, word: u32) -> Result<()> {
        if self.sections[self.current].flags & SHF_EXECINSTR == 0 {
            return Err(at.error("instructions require .text"));
        }
        let text = &mut self.sections[self.current];
        if text.size % 4 != 0 {
            return Err(at.error("instruction must be four-byte aligned"));
        }
        text.alignment = text.alignment.max(4);
        self.map_aarch64(b"$x");
        self.append_bytes(at, &word.to_le_bytes())
    }

    pub(crate) fn aarch64_literal_load(
        &mut self,
        word: u32,
        value: LiteralValue,
        at: Location,
    ) -> Result<()> {
        let instruction = self.sections[self.current].bytes.len();
        self.emit_aarch64(at, word)?;
        self.sections[self.current].literal_loads.push(LiteralLoad {
            instruction,
            value,
            at,
        });
        Ok(())
    }

    fn finish_literal_pools(&mut self) -> Result<()> {
        for section in 0..self.sections.len() {
            let loads = std::mem::take(&mut self.sections[section].literal_loads);
            let Some(first) = loads.first() else {
                continue;
            };
            self.current = section;
            // Pad to the pool with 0x00 bytes but start $d at its first slot:
            // AAELF64 §5.6.5 $d marks a sequence of data items, and the
            // pinned Clang leaves the padding in the preceding range.
            let pool = &mut self.sections[section];
            pool.alignment = pool.alignment.max(8);
            let padding = pool.size.wrapping_neg() & 7;
            self.append_bytes(first.at, &[0; 8][..padding as usize])?;
            // Reuse slots by value and assign offsets in first-use order.
            let mut slots = BTreeMap::new();
            for load in loads {
                let slot = match slots.entry(load.value) {
                    Entry::Occupied(entry) => *entry.get(),
                    Entry::Vacant(entry) => {
                        let offset = self.sections[section].bytes.len();
                        entry.insert(offset);
                        match load.value {
                            LiteralValue::Constant(value) => {
                                self.emit_bytes(load.at, &value.to_le_bytes())?;
                            }
                            LiteralValue::Symbol { symbol, addend } => {
                                self.aarch64_reference(
                                    symbol, Relocation::Abs64, addend, None, load.at,
                                )?;
                            }
                        }
                        offset
                    }
                };
                let displacement = slot as i128 - load.instruction as i128;
                let contents = &mut self.sections[section].bytes;
                let instruction = &mut contents[load.instruction..load.instruction + 4];
                Relocation::Literal.patch_local(instruction, displacement, load.at)?;
            }
        }
        Ok(())
    }

    pub(crate) fn aarch64_reference(
        &mut self,
        symbol: usize,
        kind: Relocation,
        addend: i64,
        instruction: Option<u32>,
        at: Location,
    ) -> Result<()> {
        let section = &self.sections[self.current];
        let field = section.bytes.len();
        if let Some(word) = instruction {
            self.emit_aarch64(at, word)?;
        } else {
            if section.kind == SHT_NOBITS {
                return Err(at.error("relocation requires a section with file contents"));
            }
            self.fill(at, kind.width() as u64, 0)?;
        }
        self.references.push(Reference {
            symbol,
            section: self.current,
            field,
            kind: ReferenceKind::Aarch64(kind),
            addend,
            at,
        });
        Ok(())
    }

    pub(crate) fn align(&mut self, at: Location, alignment: u64, fill: u8) -> Result<()> {
        let section = &mut self.sections[self.current];
        section.alignment = section.alignment.max(alignment);
        let padding = section.size.wrapping_neg() & (alignment - 1);
        self.last_output_at = at;
        self.fill(at, padding, fill)
    }

    pub(crate) fn align_aarch64(
        &mut self,
        at: Location,
        alignment: u64,
        fill: Option<u8>,
        maximum: Option<u64>,
    ) -> Result<()> {
        let section = &mut self.sections[self.current];
        section.alignment = section.alignment.max(alignment);
        let padding = section.size.wrapping_neg() & (alignment - 1);
        if maximum.is_some_and(|maximum| padding > maximum) {
            return Ok(());
        }
        if let Some(fill) = fill {
            return self.fill(at, padding, fill);
        }
        if !self.in_text() || !self.in_progbits() {
            return self.fill(at, padding, 0);
        }
        // Pad to an instruction boundary with 0x00, then emit A64 NOPs
        // (Arm ARM DDI 0487, NOP) under the instruction mapping symbol.
        let prefix = padding % 4;
        self.fill(at, prefix, 0)?;
        if padding > prefix {
            self.map_aarch64(b"$x");
            let section = &mut self.sections[self.current];
            let bytes = &mut section.bytes;
            let start = bytes.len();
            let count = usize::try_from(padding - prefix)
                .map_err(|_| at.error("section size out of range"))?;
            let end = start
                .checked_add(count)
                .ok_or_else(|| at.error("section size out of range"))?;
            bytes
                .try_reserve(count)
                .map_err(|_| at.error("cannot allocate section contents"))?;
            bytes.resize(end, 0);
            for word in bytes[start..end].chunks_exact_mut(4) {
                word.copy_from_slice(&0xd503_201fu32.to_le_bytes());
            }
            section.size = end as u64;
            self.last_output_at = at;
        }
        Ok(())
    }

    pub(crate) fn reference(
        &mut self,
        symbol: usize,
        kind: u32,
        addend: i64,
        trailing: usize,
        at: Location,
    ) -> Result<()> {
        let section = &self.sections[self.current];
        if section.kind == SHT_NOBITS {
            return Err(at.error("relocation requires a section with file contents"));
        }
        let field = section.bytes.len();
        let width = if kind == R_64 { 8 } else { 4 };
        self.fill(at, width, 0)?;
        let next_ip = self.sections[self.current]
            .bytes
            .len()
            .checked_add(trailing)
            .ok_or_else(|| at.error("section size out of range"))?;
        self.references.push(Reference {
            symbol,
            section: self.current,
            field,
            kind: ReferenceKind::X86 { kind, next_ip },
            addend,
            at,
        });
        Ok(())
    }

    pub(crate) fn size_expression(
        &mut self,
        symbol: usize,
        end: Endpoint,
        start: Endpoint,
        at: Location,
    ) {
        self.sizes.push(SizeExpression {
            symbol,
            end,
            start,
            here: (self.current as u16 + 1, self.sections[self.current].size),
            at,
        });
    }

    pub(crate) fn constant_field(
        &mut self,
        difference: LabelDifference,
        width: usize,
        signed: bool,
        at: Location,
    ) -> Result<()> {
        if !self.in_progbits() {
            return Err(at.error("label difference requires a section with file contents"));
        }
        let offset = self.sections[self.current].bytes.len();
        self.fill(at, width as u64, 0)?;
        self.constants.push(ConstantField {
            difference,
            section: self.current,
            offset,
            width,
            signed,
            at,
        });
        Ok(())
    }

    fn resolve_constants(&mut self) -> Result<()> {
        for field in &self.constants {
            let here = (field.section as u16 + 1, field.offset as u64);
            let (end_section, end) = self.endpoint(field.difference.end, here);
            let (start_section, start) = self.endpoint(field.difference.start, here);
            if end_section == SHN_UNDEF || start_section == SHN_UNDEF {
                return Err(field.at.error("undefined label in label difference"));
            }
            if end_section != start_section {
                return Err(field.at.error("label difference requires a common section"));
            }
            let value = i128::from(end) - i128::from(start) + i128::from(field.difference.addend);
            let sign_bit = 1i128 << (field.width * 8 - 1);
            let maximum = if field.signed { sign_bit } else { sign_bit * 2 } - 1;
            if !(-sign_bit..=maximum).contains(&value) {
                return Err(field
                    .at
                    .error("label difference out of range for field width"));
            }
            self.sections[field.section].bytes[field.offset..field.offset + field.width]
                .copy_from_slice(&value.to_le_bytes()[..field.width]);
        }
        Ok(())
    }

    fn resolve_references(&mut self) -> Result<()> {
        for reference in &self.references {
            let Reference {
                symbol,
                section,
                field,
                kind,
                addend,
                at,
            } = *reference;
            let target = &mut self.symbols[symbol];
            if target.section == SHN_UNDEF && target.binding == STB_LOCAL {
                // ELF gABI §5.2: a reference to a definition in another
                // object is global. GNU A64 reserves .L names for locals.
                if self.target != Target::Aarch64 || target.name.starts_with(".L") {
                    return Err(at.error("undefined label in symbol expression"));
                }
                target.binding = STB_GLOBAL;
            }
            let same_section = usize::from(target.section) == section + 1;
            let contents = &mut self.sections[section];
            let (kind, addend) = match kind {
                ReferenceKind::X86 { kind, next_ip } => {
                    if (kind == R_TPOFF32) != (target.kind == STT_TLS) {
                        return Err(at.error("TPOFF32 requires a TLS symbol and vice versa"));
                    }
                    if kind == R_PC32 && same_section && target.binding != STB_WEAK {
                        let displacement =
                            i64::try_from(i128::from(target.value) - next_ip as i128)
                                .ok()
                                .and_then(|distance| distance.checked_add(addend))
                                .and_then(|value| i32::try_from(value).ok())
                                .ok_or_else(|| {
                                    at.error("relative displacement out of rel32 range")
                                })?;
                        contents.bytes[field..field + 4]
                            .copy_from_slice(&displacement.to_le_bytes());
                        continue;
                    }
                    // The psABI uses P (the field address) while the ISA uses next IP.
                    let addend = if matches!(kind, R_PC32 | R_PLT32 | R_GOTPCREL) {
                        addend
                            .checked_sub((next_ip - field) as i64)
                            .ok_or_else(|| at.error("relative relocation addend out of range"))?
                    } else {
                        addend
                    };
                    (kind, addend)
                }
                ReferenceKind::Aarch64(kind) => {
                    if kind.uses_tls() != (target.kind == STT_TLS) {
                        return Err(
                            at.error("AArch64 TLS relocation requires a TLS symbol and vice versa")
                        );
                    }
                    // A nonlocal A64 target needs linker symbol resolution
                    // even when the assembler has a same-section definition.
                    if same_section
                        && target.binding == STB_LOCAL
                        && kind.patch_local(
                            &mut contents.bytes[field..field + 4],
                            i128::from(target.value) + i128::from(addend) - field as i128,
                            at,
                        )?
                    {
                        continue;
                    }
                    (kind as u32, addend)
                }
            };
            contents.relocations.push(Rela {
                offset: field as u64,
                // object_symbols prepends the AArch64 mapping symbols before
                // bobj assigns the final ELF symbol indices.
                symbol: u32::try_from(self.mappings.len() + symbol)
                    .map_err(|_| at.error("too many symbols"))?,
                kind,
                addend,
            });
        }
        Ok(())
    }

    fn endpoint(&self, endpoint: Endpoint, here: (u16, u64)) -> (u16, u64) {
        match endpoint {
            Endpoint::Here => here,
            Endpoint::Symbol(index) => {
                let symbol = &self.symbols[index];
                (symbol.section, symbol.value)
            }
        }
    }

    fn resolve_sizes(&mut self) -> Result<()> {
        for expression in &self.sizes {
            let (end_section, end) = self.endpoint(expression.end, expression.here);
            let (start_section, start) = self.endpoint(expression.start, expression.here);
            if end_section == SHN_UNDEF || start_section == SHN_UNDEF {
                return Err(expression.at.error("undefined label in symbol size"));
            }
            if start_section != end_section || end < start {
                return Err(expression
                    .at
                    .error("symbol size requires a nonnegative same-section difference"));
            }
            self.symbols[expression.symbol].size = end - start;
        }
        Ok(())
    }

    fn object_symbols(&self) -> Result<Vec<RelSymbol<'_>>> {
        let mut out = Vec::with_capacity(self.symbols.len() + self.mappings.len());
        // AAELF64 §5.6.5: local STT_NOTYPE symbols delimit code and data.
        out.extend(
            self.mappings
                .iter()
                .map(|&(section, value, name)| RelSymbol {
                    name,
                    section: section as u16 + 1,
                    kind: STT_NOTYPE,
                    binding: STB_LOCAL,
                    other: 0,
                    value,
                    size: 0,
                }),
        );
        for symbol in &self.symbols {
            let size_at = symbol.size_at.unwrap_or(symbol.first_use);
            if symbol.section == SHN_UNDEF {
                if symbol.binding == STB_LOCAL {
                    return Err(symbol.first_use.error("undefined local symbol"));
                }
                if symbol.size != 0 {
                    return Err(size_at.error("undefined symbol cannot have a size"));
                }
            } else {
                let section = &self.sections[usize::from(symbol.section) - 1];
                if (symbol.kind == STT_TLS) != (section.flags & SHF_TLS != 0) {
                    return Err(symbol
                        .first_use
                        .error("TLS symbol requires a TLS section and vice versa"));
                }
                if symbol.size > section.size - symbol.value {
                    return Err(size_at.error("symbol size extends beyond its section"));
                }
            }
            out.push(RelSymbol {
                name: symbol.name.as_bytes(),
                section: symbol.section,
                kind: symbol.kind,
                binding: symbol.binding,
                other: symbol.visibility,
                value: symbol.value,
                size: symbol.size,
            });
        }
        Ok(out)
    }

    pub(crate) fn finish(mut self) -> Result<Vec<u8>> {
        self.finish_literal_pools()?;
        self.resolve_sizes()?;
        self.resolve_aliases()?;
        self.resolve_constants()?;
        self.resolve_references()?;
        let symbols = self.object_symbols()?;
        let sections: Vec<_> = self
            .sections
            .iter()
            .map(|section| RelSection {
                name: section.name.as_bytes(),
                kind: section.kind,
                flags: section.flags,
                alignment: section.alignment,
                bytes: &section.bytes,
                size: section.size,
                relocations: &section.relocations,
            })
            .collect();
        let machine = match self.target {
            Target::X86_64 => EM_X86_64,
            Target::Aarch64 => EM_AARCH64,
        };
        write_rel(machine, &sections, &symbols)
            .map_err(|error| self.last_output_at.error(error.message))
    }
}
