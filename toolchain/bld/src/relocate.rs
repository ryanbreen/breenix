//! Static relocations. AMD64 psABI §§4.4 and 10.3 and AAELF64 2025Q1 §5.7.

use std::collections::{hash_map::Entry, HashMap};

use bobj::elf::aarch64::{self, *};
use bobj::elf::amd64::*;
use bobj::elf::{
    Rela, SectionHeader, SHF_ALLOC, SHF_EXECINSTR, SHF_TLS, SHF_WRITE, SHN_ABS, SHN_UNDEF,
    SHT_NOBITS, SHT_PROGBITS, STB_LOCAL, STB_WEAK, STT_FUNC, STT_TLS,
};

/// GNU's extension of the gABI: the address is what the function returns.
pub(crate) const STT_GNU_IFUNC: u8 = 10;
/// Breenix libc's weak fallback names the header that PHDRS FILEHDR covers (gABI §7.1, GNU ld §3.8).
pub(crate) const EHDR_START: &[u8] = b"__ehdr_start";

use crate::layout::{Image, Veneers};
use crate::object::{Definition, Link, Object, ObjectSymbol, Section, SectionId, SymbolKey};
use crate::{display, Machine, Result};

const GOT_ENTRY_SIZE: u64 = 8;
// AAELF64 2025Q1 §5.7.5, static data relocations.
pub(crate) const R_AARCH64_PREL64: u32 = 260;
// AAELF64 2025Q1 §5.7.6, GOT-relative instruction relocations.
const R_AARCH64_ADR_GOT_PAGE: u32 = 311;
const R_AARCH64_LD64_GOT_LO12_NC: u32 = 312;
// AAELF64 2025Q1 §5.7.11.4, Local Exec TLS relocations.
const R_AARCH64_TLSLE_ADD_TPREL_HI12: u32 = 549;
const R_AARCH64_TLSLE_ADD_TPREL_LO12_NC: u32 = 551;

pub(crate) const VENEER_SIZE: u64 = 12;
const ADR_MASK: u32 = 0x60ff_ffe0;
const BRANCH_MASK: u32 = 0x03ff_ffff;
const LO12_MASK: u32 = 0x003f_fc00;

pub(crate) fn gotpcrel(kind: u32) -> bool {
    matches!(kind, R_GOTPCREL | R_GOTPCRELX | R_REX_GOTPCRELX)
}

pub(crate) fn aarch64_got(kind: u32) -> bool {
    matches!(kind, R_AARCH64_ADR_GOT_PAGE | R_AARCH64_LD64_GOT_LO12_NC)
}

fn aarch64_long_branch(kind: u32) -> bool {
    matches!(kind, R_AARCH64_CALL26 | R_AARCH64_JUMP26)
}

pub(crate) fn amd64_field_width(kind: u32) -> Option<u64> {
    // AMD64 psABI Table 4.9 and Appendix B.2.
    Some(match kind {
        R_NONE => 0,
        R_64 | R_PC64 | R_TPOFF64 => 8,
        R_PC32 | R_PLT32 | R_32 | R_32S | R_GOTPCREL | R_GOTPCRELX | R_REX_GOTPCRELX
        | R_TPOFF32 => 4,
        _ => return None,
    })
}

pub(crate) fn symbol_key(object: usize, index: u32, symbol: &ObjectSymbol) -> SymbolKey {
    if symbol.binding == STB_LOCAL {
        SymbolKey::Local(object, index)
    } else {
        SymbolKey::Global(symbol.name.clone())
    }
}

fn relocation_name(kind: u32) -> &'static str {
    // AMD64 psABI Tables 4.9–4.10. Known but unsupported kinds retain their names.
    const NAMES: [&str; 43] = [
        "R_X86_64_NONE",
        "R_X86_64_64",
        "R_X86_64_PC32",
        "R_X86_64_GOT32",
        "R_X86_64_PLT32",
        "R_X86_64_COPY",
        "R_X86_64_GLOB_DAT",
        "R_X86_64_JUMP_SLOT",
        "R_X86_64_RELATIVE",
        "R_X86_64_GOTPCREL",
        "R_X86_64_32",
        "R_X86_64_32S",
        "R_X86_64_16",
        "R_X86_64_PC16",
        "R_X86_64_8",
        "R_X86_64_PC8",
        "R_X86_64_DTPMOD64",
        "R_X86_64_DTPOFF64",
        "R_X86_64_TPOFF64",
        "R_X86_64_TLSGD",
        "R_X86_64_TLSLD",
        "R_X86_64_DTPOFF32",
        "R_X86_64_GOTTPOFF",
        "R_X86_64_TPOFF32",
        "R_X86_64_PC64",
        "R_X86_64_GOTOFF64",
        "R_X86_64_GOTPC32",
        "R_X86_64_GOT64",
        "R_X86_64_GOTPCREL64",
        "R_X86_64_GOTPC64",
        "",
        "R_X86_64_PLTOFF64",
        "R_X86_64_SIZE32",
        "R_X86_64_SIZE64",
        "R_X86_64_GOTPC32_TLSDESC",
        "R_X86_64_TLSDESC_CALL",
        "R_X86_64_TLSDESC",
        "R_X86_64_IRELATIVE",
        "R_X86_64_RELATIVE64",
        "",
        "",
        "R_X86_64_GOTPCRELX",
        "R_X86_64_REX_GOTPCRELX",
    ];
    NAMES
        .get(kind as usize)
        .copied()
        .filter(|name| !name.is_empty())
        .unwrap_or("unknown AMD64 relocation")
}

pub(crate) fn relocation_error(
    object: &Object,
    target: &Section,
    rela: Rela,
    reason: &str,
) -> String {
    let symbol = &object.symbols[rela.symbol as usize];
    let name = if !symbol.name.is_empty() {
        display(&symbol.name)
    } else if let Some(section) = object.sections.get(usize::from(symbol.section)) {
        // A section symbol has no name of its own.
        format!("section {}", display(&section.name)).into()
    } else {
        "<unnamed>".into()
    };
    let (prefix, kind) = match object.machine {
        Machine::Amd64 => ("", relocation_name(rela.kind)),
        Machine::Aarch64 => ("R_AARCH64_", aarch64::relocation_name(rela.kind)),
    };
    format!(
        "{}: {}+{:#x}: {prefix}{kind} ({}) {name}: {reason}",
        object.path,
        display(&target.name),
        rela.offset,
        rela.kind
    )
}

fn field_offset(
    target: &Section,
    rela: Rela,
    width: u64,
) -> std::result::Result<u64, &'static str> {
    if target.header.kind == SHT_NOBITS
        || target
            .header
            .size
            .checked_sub(width)
            .is_none_or(|last| rela.offset > last)
    {
        return Err("relocation field outside section bytes");
    }
    Ok(target.output_offset + rela.offset)
}

fn write_immediate(field: &mut [u8], mask: u32, bits: u32) {
    let word = u32::from_le_bytes(field.try_into().expect("A64 instructions are four bytes"));
    field.copy_from_slice(&((word & !mask) | (bits & mask)).to_le_bytes());
}

fn signed_immediate(value: i128, bits: u32, shift: u32) -> std::result::Result<u32, &'static str> {
    if value & ((1 << shift) - 1) != 0 {
        return Err("relocation displacement is not aligned");
    }
    let limit = 1 << (bits + shift - 1);
    if !(-limit..limit).contains(&value) {
        return Err("relocation overflow (signed immediate)");
    }
    Ok(((value >> shift) as u32) & ((1 << bits) - 1))
}

fn adrp_bits(address: i128, place: i128) -> std::result::Result<u32, &'static str> {
    let page = |address: i128| address & !0xfff;
    let immediate = signed_immediate(page(address) - page(place), 21, 12)?;
    Ok(adr_bits(immediate))
}

fn adr_bits(immediate: u32) -> u32 {
    ((immediate & 3) << 29) | ((immediate >> 2) << 5)
}

pub(crate) fn veneer_skip(displacement: u64) -> std::result::Result<[u8; 4], &'static str> {
    let immediate = signed_immediate(i128::from(displacement), 26, 2)?;
    Ok((0x1400_0000 | immediate).to_le_bytes()) // B
}

impl Link {
    /// Give a GOT slot to each symbol that needs one.
    pub(crate) fn assign_got_slots(&mut self) -> Result<()> {
        let uses_got = match self.machine() {
            Machine::Amd64 => gotpcrel,
            Machine::Aarch64 => aarch64_got,
        };
        for (object_id, object) in self.objects.iter().enumerate() {
            for target in object.sections.iter().filter(|section| section.live) {
                for &table in &target.relocation_tables {
                    for &rela in &object.relocations[table].entries {
                        if !uses_got(rela.kind) {
                            continue;
                        }
                        if rela.symbol == 0 {
                            return Err(relocation_error(
                                object,
                                target,
                                rela,
                                "GOT relocation requires a symbol",
                            ));
                        }
                        if object.machine == Machine::Aarch64 && rela.addend != 0 {
                            return Err(relocation_error(
                                object,
                                target,
                                rela,
                                "GOT relocation requires a zero addend",
                            ));
                        }
                        let symbol = &object.symbols[rela.symbol as usize];
                        let next = self.got_slots.len();
                        if let Entry::Vacant(entry) =
                            self.got_slots
                                .entry(symbol_key(object_id, rela.symbol, symbol))
                        {
                            entry.insert(next);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn allocate_got(&mut self) -> Result<()> {
        let size = (self.got_slots.len() as u64)
            .checked_mul(GOT_ENTRY_SIZE)
            .ok_or("bld: GOT size overflow")?;
        if size != 0 {
            self.got = Some(self.add_synthetic(
                "bld (GOT)",
                b".got",
                SectionHeader {
                    kind: SHT_PROGBITS,
                    flags: SHF_ALLOC | SHF_WRITE,
                    alignment: GOT_ENTRY_SIZE,
                    entry_size: GOT_ENTRY_SIZE,
                    size,
                    ..SectionHeader::default()
                },
            ));
        }
        Ok(())
    }

    fn write_got_slot(
        &self,
        image: &mut Image,
        object: usize,
        symbol: u32,
        address: u64,
    ) -> std::result::Result<u64, &'static str> {
        let key = symbol_key(
            object,
            symbol,
            &self.objects[object].symbols[symbol as usize],
        );
        let slot = self.got_slots[&key] as u64;
        let offset =
            self.section(self.got.ok_or("missing GOT")?).output_offset + slot * GOT_ENTRY_SIZE;
        image.bytes[offset as usize..(offset + GOT_ENTRY_SIZE) as usize]
            .copy_from_slice(&address.to_le_bytes());
        Ok(offset)
    }

    pub(crate) fn reserve_aarch64_veneers(&self, veneers: &mut Veneers) -> bool {
        let mut changed = false;
        for (object_id, object) in self.objects.iter().enumerate() {
            for table in &object.relocations {
                let target = &object.sections[table.target];
                if !target.live || target.header.flags & SHF_EXECINSTR == 0 {
                    continue;
                }
                let input = (object_id, table.target);
                for &rela in &table.entries {
                    if !aarch64_long_branch(rela.kind) {
                        continue;
                    }
                    let Ok(offset) = field_offset(target, rela, 4) else {
                        continue; // The relocation pass reports the bad field.
                    };
                    let Ok(Some(address)) = self.branch_address(object_id, rela.symbol) else {
                        continue;
                    };
                    let place = self.script.base + offset;
                    let displacement =
                        i128::from(address) + i128::from(rela.addend) - i128::from(place);
                    if place & 3 != 0
                        || displacement & 3 != 0
                        || signed_immediate(displacement, 26, 2).is_ok()
                        || !self.aarch64_veneer_allowed(input, rela.symbol)
                    {
                        continue;
                    }
                    if let std::collections::btree_map::Entry::Vacant(entry) = veneers
                        .entry(input)
                        .or_default()
                        .entry((rela.symbol, rela.addend))
                    {
                        entry.insert(0); // Assigned when layout places the pool.
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    fn aarch64_veneer_allowed(&self, input: SectionId, index: u32) -> bool {
        // AAELF64 §5.7.7 permits veneers for function symbols, definitions
        // in another input section, or references undefined in the link unit.
        if index == 0 {
            return false;
        }
        let reference = &self.objects[input.0].symbols[index as usize];
        let (object, symbol) = if reference.binding == STB_LOCAL {
            (input.0, reference)
        } else {
            let Some(global) = self.globals.get(reference.name.as_ref()) else {
                return true;
            };
            match global.definition {
                Definition::Undefined | Definition::Common => return true,
                _ => {
                    let (object, symbol) = global.origin;
                    (object, &self.objects[object].symbols[symbol])
                }
            }
        };
        symbol.kind == STT_FUNC
            || (symbol.section != SHN_ABS && (object, usize::from(symbol.section)) != input)
    }

    pub(crate) fn entry_address(&self) -> Result<u64> {
        let entry = &self.globals[self.script.entry.as_slice()];
        let name = display(&self.script.entry);
        if entry.definition == Definition::Undefined {
            return Err(format!("bld: missing entry symbol {name}"));
        }
        let (obj, sym) = entry.origin;
        let object = &self.objects[obj];
        let symbol = &object.symbols[sym];
        let section = object
            .sections
            .get(usize::from(symbol.section))
            .filter(|section| {
                section.live
                    && section.header.flags & SHF_EXECINSTR != 0
                    && symbol.value < section.header.size
            })
            .ok_or_else(|| {
                format!(
                    "{}: entry symbol {name} is outside executable code",
                    object.path
                )
            })?;
        Ok(self.script.base + section.output_offset + symbol.value)
    }

    fn symbol_address(
        &self,
        object: usize,
        index: u32,
        tls: bool,
    ) -> std::result::Result<Option<u64>, &'static str> {
        let tls_definition = "TLS relocation requires a TLS definition";
        if index == 0 {
            return if tls {
                Err(tls_definition)
            } else {
                Ok(Some(0))
            }; // gABI §6.1: STN_UNDEF.
        }
        let mut object = &self.objects[object];
        let mut symbol = &object.symbols[index as usize];
        if symbol.binding != STB_LOCAL {
            let global = self
                .globals
                .get(symbol.name.as_ref())
                .filter(|global| global.definition != Definition::Undefined);
            match global {
                None if tls => return Err(tls_definition),
                None if symbol.name.as_ref() == EHDR_START => return Ok(Some(self.script.base)),
                None if symbol.binding == STB_WEAK => return Ok(None),
                // The loader fills in what a shared object takes from another one.
                None if self.shared.is_some() => return Ok(Some(0)),
                None => return Err("undefined symbol"),
                Some(global) if global.definition == Definition::Common => {
                    if tls {
                        return Err(tls_definition);
                    }
                    let section = self
                        .common
                        .ok_or("common symbol has no allocated storage")?;
                    return Ok(Some(
                        self.script.base
                            + self.section(section).output_offset
                            + global.common_offset,
                    ));
                }
                Some(global) => {
                    object = &self.objects[global.origin.0];
                    symbol = &object.symbols[global.origin.1];
                }
            }
        }
        if symbol.kind == STT_GNU_IFUNC {
            return Err("indirect function is unsupported");
        }
        if symbol.section == SHN_ABS && !tls {
            return Ok(Some(symbol.value));
        }
        let section = object
            .sections
            .get(usize::from(symbol.section))
            .filter(|section| section.live && section.eligible() && symbol.section != SHN_UNDEF)
            .ok_or("symbol has no allocated section")?;
        if tls != (symbol.kind == STT_TLS) || tls != (section.header.flags & SHF_TLS != 0) {
            return Err("relocation and symbol have incompatible TLS types");
        }
        if symbol.value > section.header.size {
            return Err("symbol offset outside section");
        }
        Ok(Some(
            self.script.base + section.output_offset + symbol.value,
        ))
    }

    /// Where a call goes: the stub, if another object may have the function.
    fn branch_address(
        &self,
        object: usize,
        index: u32,
    ) -> std::result::Result<Option<u64>, &'static str> {
        let symbol = &self.objects[object].symbols[index as usize];
        match self.stub_address(&symbol.name) {
            Some(address) if symbol.binding != STB_LOCAL => Ok(Some(address)),
            _ => self.symbol_address(object, index, false),
        }
    }

    pub(crate) fn relocate(&self, image: &mut Image) -> Result<()> {
        for (object_id, object) in self.objects.iter().enumerate() {
            for table in &object.relocations {
                let target = &object.sections[table.target];
                if !target.live {
                    continue;
                }
                for &rela in &table.entries {
                    let result = match object.machine {
                        Machine::Amd64 => {
                            self.apply_amd64_relocation(image, object_id, target, rela)
                        }
                        Machine::Aarch64 => self.apply_aarch64_relocation(
                            image,
                            (object_id, table.target),
                            target,
                            rela,
                        ),
                    };
                    result.map_err(|reason| relocation_error(object, target, rela, reason))?;
                }
            }
        }
        Ok(())
    }

    /// Apply the relocations of a section that no load has, which `bytes` starts with. DWARF
    /// says nothing of an address whose code is gone, and the tools take the highest one for
    /// that, or the one below it in the lists where the highest has a meaning.
    pub(crate) fn relocate_debug(
        &self,
        id: SectionId,
        name: &[u8],
        offsets: &HashMap<SectionId, u64>,
        bytes: &mut [u8],
    ) {
        let object = &self.objects[id.0];
        let gone = match name {
            b".debug_ranges" | b".debug_loc" => u64::MAX - 1,
            _ => u64::MAX,
        };
        for &table in &self.section(id).relocation_tables {
            for rela in &object.relocations[table].entries {
                let width = match (object.machine, rela.kind) {
                    (Machine::Amd64, R_64) | (Machine::Aarch64, R_AARCH64_ABS64) => 8,
                    (Machine::Amd64, R_32) | (Machine::Aarch64, R_AARCH64_ABS32) => 4,
                    // A thread's variable has no address here.
                    _ => continue,
                };
                let place = usize::try_from(rela.offset).ok();
                let Some(field) = place.and_then(|start| bytes.get_mut(start..)?.get_mut(..width))
                else {
                    continue;
                };
                let symbol = &object.symbols[rela.symbol as usize];
                let origin = match self.globals.get(symbol.name.as_ref()) {
                    Some(global) if symbol.binding != STB_LOCAL => global.origin,
                    _ => (id.0, rela.symbol as usize),
                };
                let symbol = &self.objects[origin.0].symbols[origin.1];
                let target = (origin.0, usize::from(symbol.section));
                let section = self.objects[target.0].sections.get(target.1);
                let value = match (offsets.get(&target), section) {
                    (Some(&start), _) => start
                        .wrapping_add(symbol.value)
                        .wrapping_add_signed(rela.addend),
                    (None, Some(section)) if section.live => (self.script.base
                        + section.output_offset)
                        .wrapping_add(symbol.value)
                        .wrapping_add_signed(rela.addend),
                    _ => gone,
                };
                field.copy_from_slice(&value.to_le_bytes()[..width]);
            }
        }
    }

    fn apply_amd64_relocation(
        &self,
        image: &mut Image,
        object: usize,
        target: &Section,
        rela: Rela,
    ) -> std::result::Result<(), &'static str> {
        // psABI Table 4.9 and Appendix B.2. For statically bound PLT32 L is S;
        // the X forms can use the ordinary GOT slot without relaxation.
        let width = amd64_field_width(rela.kind).ok_or("unsupported relocation")?;
        if width == 0 {
            return Ok(());
        }
        let field = field_offset(target, rela, width)?;
        let tls = matches!(rela.kind, R_TPOFF32 | R_TPOFF64);
        let symbol_address = if rela.kind == R_PLT32 {
            self.branch_address(object, rela.symbol)?
        } else {
            self.symbol_address(object, rela.symbol, tls)?
        }
        .unwrap_or(0);
        let value = if gotpcrel(rela.kind) {
            self.write_got_slot(image, object, rela.symbol, symbol_address)?
                .wrapping_sub(field)
        } else if tls {
            symbol_address.wrapping_sub(image.thread_pointer().ok_or("missing TLS template")?)
        } else if matches!(rela.kind, R_PC32 | R_PLT32 | R_PC64) {
            symbol_address.wrapping_sub(self.script.base + field)
        } else {
            symbol_address
        };
        let value = value.wrapping_add_signed(rela.addend);
        if rela.kind == R_32 && u32::try_from(value).is_err() {
            return Err("relocation overflow (unsigned 32-bit)");
        }
        if width == 4 && rela.kind != R_32 && i32::try_from(value as i64).is_err() {
            return Err("relocation overflow (signed 32-bit)");
        }
        image.bytes[field as usize..(field + width) as usize]
            .copy_from_slice(&value.to_le_bytes()[..width as usize]);
        Ok(())
    }

    fn apply_aarch64_relocation(
        &self,
        image: &mut Image,
        input: SectionId,
        target: &Section,
        rela: Rela,
    ) -> std::result::Result<(), &'static str> {
        let kind = rela.kind;
        let (width, instruction, pc_relative) = match kind {
            R_AARCH64_NONE | R_AARCH64_NONE_LEGACY => return Ok(()),
            R_AARCH64_ABS64 => (8, false, false),
            R_AARCH64_PREL64 => (8, false, true),
            R_AARCH64_ABS32 => (4, false, false),
            R_AARCH64_PREL32 => (4, false, true),
            R_AARCH64_ADD_ABS_LO12_NC
            | R_AARCH64_LDST8_ABS_LO12_NC
            | R_AARCH64_LDST16_ABS_LO12_NC
            | R_AARCH64_LDST32_ABS_LO12_NC
            | R_AARCH64_LDST64_ABS_LO12_NC
            | R_AARCH64_LDST128_ABS_LO12_NC
            | R_AARCH64_ADR_GOT_PAGE
            | R_AARCH64_LD64_GOT_LO12_NC
            | R_AARCH64_TLSLE_ADD_TPREL_HI12
            | R_AARCH64_TLSLE_ADD_TPREL_LO12_NC => (4, true, false),
            R_AARCH64_ADR_PREL_PG_HI21
            | R_AARCH64_ADR_PREL_LO21
            | R_AARCH64_CALL26
            | R_AARCH64_JUMP26
            | R_AARCH64_CONDBR19
            | R_AARCH64_TSTBR14
            | R_AARCH64_LD_PREL_LO19 => (4, true, true),
            _ => return Err("unsupported relocation"),
        };
        let offset = field_offset(target, rela, width)?;
        let place = self.script.base + offset;
        if instruction && place & 3 != 0 {
            return Err("relocation instruction is not 4-byte aligned");
        }
        let range = offset as usize..(offset + width) as usize;
        let tls = matches!(
            kind,
            R_AARCH64_TLSLE_ADD_TPREL_HI12 | R_AARCH64_TLSLE_ADD_TPREL_LO12_NC
        );
        let symbol = if aarch64_long_branch(kind) {
            self.branch_address(input.0, rela.symbol)?
        } else {
            self.symbol_address(input.0, rela.symbol, tls)?
        };
        if symbol.is_none() && aarch64_long_branch(kind) {
            // AAELF64 §5.7.7: an unresolved weak call falls through. It leaves the jump open, and
            // Debian's ld does the same with it.
            image.bytes[range].copy_from_slice(&0xd503_201fu32.to_le_bytes()); // NOP
            return Ok(());
        }
        if symbol.is_none()
            && kind == R_AARCH64_ADR_PREL_PG_HI21
            && (0..4096).contains(&rela.addend)
        {
            // AAELF64 §5.7.6 allows a MOV of zero, so that the ADD after it gives address zero.
            let word =
                u32::from_le_bytes(image.bytes[range.clone()].try_into().expect("four bytes"));
            image.bytes[range].copy_from_slice(&(0xd280_0000 | word & 31).to_le_bytes()); // MOVZ
            return Ok(());
        }
        // AAELF64 §5.6.1 defines S for unresolved weak references.
        let address = symbol.unwrap_or(if pc_relative { place } else { 0 });
        let place = i128::from(place);
        let sum = if aarch64_got(kind) {
            let slot = self.write_got_slot(image, input.0, rela.symbol, address)?;
            i128::from(self.script.base + slot)
        } else if tls {
            let tp = image.thread_pointer().ok_or("missing TLS template")?;
            i128::from(address) - i128::from(tp) + i128::from(rela.addend)
        } else {
            i128::from(address) + i128::from(rela.addend)
        };
        if aarch64_long_branch(kind) {
            let immediate = self.aarch64_branch_bits(image, input, rela, sum, place)?;
            write_immediate(&mut image.bytes[range], BRANCH_MASK, immediate);
            return Ok(());
        }
        let field = &mut image.bytes[range];

        // AAELF64 §§5.7.3.3, 5.7.5–5.7.6. Check X before extracting
        // bits, then insert them in the fields from Arm ARM DDI 0487 M.b.
        match kind {
            R_AARCH64_ABS64 => field.copy_from_slice(&(sum as u64).to_le_bytes()),
            R_AARCH64_PREL64 => field.copy_from_slice(&((sum - place) as u64).to_le_bytes()),
            R_AARCH64_ABS32 | R_AARCH64_PREL32 => {
                let value = if pc_relative { sum - place } else { sum };
                if !(-(1 << 31)..(1 << 32)).contains(&value) {
                    return Err("relocation overflow (32-bit data)");
                }
                field.copy_from_slice(&(value as u32).to_le_bytes());
            }
            R_AARCH64_ADR_PREL_PG_HI21 | R_AARCH64_ADR_GOT_PAGE => {
                write_immediate(field, ADR_MASK, adrp_bits(sum, place)?);
            }
            R_AARCH64_ADR_PREL_LO21 => {
                let immediate = signed_immediate(sum - place, 21, 0)?;
                write_immediate(field, ADR_MASK, adr_bits(immediate));
            }
            R_AARCH64_LD_PREL_LO19 | R_AARCH64_CONDBR19 => {
                let imm = signed_immediate(sum - place, 19, 2)?;
                write_immediate(field, 0x00ff_ffe0, imm << 5);
            }
            R_AARCH64_TSTBR14 => {
                let imm = signed_immediate(sum - place, 14, 2)?;
                write_immediate(field, 0x0007_ffe0, imm << 5);
            }
            R_AARCH64_TLSLE_ADD_TPREL_HI12 => {
                if !(0..(1 << 24)).contains(&sum) {
                    return Err("relocation overflow (unsigned 24-bit TLS offset)");
                }
                write_immediate(field, LO12_MASK, ((sum >> 12) as u32) << 10);
            }
            R_AARCH64_TLSLE_ADD_TPREL_LO12_NC => {
                write_immediate(field, LO12_MASK, ((sum as u32) & 0xfff) << 10);
            }
            _ => {
                let shift = match kind {
                    R_AARCH64_LDST16_ABS_LO12_NC => 1,
                    R_AARCH64_LDST32_ABS_LO12_NC => 2,
                    R_AARCH64_LDST64_ABS_LO12_NC | R_AARCH64_LD64_GOT_LO12_NC => 3,
                    R_AARCH64_LDST128_ABS_LO12_NC => 4,
                    _ => 0,
                };
                if sum & ((1 << shift) - 1) != 0 {
                    return Err("relocation address is not aligned to the access size");
                }
                let imm = ((sum as u32) & 0xfff) >> shift;
                write_immediate(field, LO12_MASK, imm << 10);
            }
        }
        Ok(())
    }

    fn aarch64_branch_bits(
        &self,
        image: &mut Image,
        input: SectionId,
        rela: Rela,
        target: i128,
        place: i128,
    ) -> std::result::Result<u32, &'static str> {
        let reason = match signed_immediate(target - place, 26, 2) {
            Ok(immediate) => return Ok(immediate),
            Err(reason) => reason,
        };
        let offset = image.veneer_offset(input, rela).ok_or(reason)?;
        let veneer = i128::from(self.script.base + offset);
        let branch = signed_immediate(veneer - place, 26, 2)
            .map_err(|_| "relocation overflow (branch cannot reach veneer)")?;
        let page = adrp_bits(target, veneer)
            .map_err(|_| "relocation overflow (veneer ADRP cannot reach target)")?;
        // AAPCS64 §6.5.1 permits clobbering IP0. BR preserves the caller's
        // link register for BL and leaves it untouched for B.
        // Arm ARM DDI 0487 M.b C6.2.13, C6.2.5 and C6.2.46.
        let words = [
            0x9000_0010 | page,                              // ADRP x16, target page
            0x9100_0210 | (((target as u32) & 0xfff) << 10), // ADD x16, x16, #lo12
            0xd61f_0200,                                     // BR x16
        ];
        for (field, word) in image.bytes[offset as usize..(offset + VENEER_SIZE) as usize]
            .chunks_exact_mut(4)
            .zip(words)
        {
            field.copy_from_slice(&word.to_le_bytes());
        }
        Ok(branch)
    }
}
