//! ELF gABI §§2, 3 and 7: static executable sections and program headers.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bobj::elf::{
    Header, ProgramHeader, Rela, SectionHeader, ET_DYN, ET_EXEC, PF_R, PF_W, PF_X, PT_GNU_STACK,
    PT_LOAD, PT_TLS, SHF_ALLOC, SHF_EXECINSTR, SHF_GROUP, SHF_TLS, SHF_WRITE, SHN_ABS,
    SHN_LORESERVE, SHT_DYNSYM, SHT_NOBITS, SHT_PROGBITS, SHT_RELA, SHT_STRTAB, STB_GLOBAL,
};

use crate::eh_frame::{self, Index, PT_GNU_EH_FRAME};
use crate::object::{
    add_string, Definition, Link, ObjectSymbol, Section, SectionId, SHF_GNU_RETAIN,
};
use crate::relocate::{veneer_skip, VENEER_SIZE};
use crate::script::{LoadRole, Value};
use crate::shared::{LINKS, PT_DYNAMIC, PT_GNU_RELRO, SHT_DYNAMIC, SHT_HASH};
use crate::{align_up, Machine, Result, IMAGE_BASE, PAGE_SIZE};

const SHF_MERGE: u64 = 0x10;
const SHF_STRINGS: u64 = 0x20;
// ELF gABI Tables 3.2 and 3.8, with ELF64 addresses in each array (Table 1.2).
const SHT_INIT_ARRAY: u32 = 14;
const SHT_FINI_ARRAY: u32 = 15;
const SHT_PREINIT_ARRAY: u32 = 16;
const ARRAY_ENTRY_SIZE: u64 = 8;
pub(crate) const SHT_X86_64_UNWIND: u32 = 0x7000_0001; // AMD64 psABI §4.2.2, Table 4.2.
const LOAD_COUNT: usize = 3;
// PT_DYNAMIC and PT_GNU_RELRO.
const SHARED_COUNT: usize = 2;

// One pool per caller input section, keyed by symbol and addend so a B and
// a BL to the same destination can share the same IP0 veneer.
pub(crate) type Veneers = BTreeMap<SectionId, BTreeMap<(u32, i64), u64>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Text,
    Rodata,
    Data,
    Tdata,
    Tbss,
    Bss,
}

impl Phase {
    fn load(self) -> LoadRole {
        match self {
            Self::Text => LoadRole::Text,
            Self::Rodata => LoadRole::Rodata,
            _ => LoadRole::Data,
        }
    }

    fn from_load(load: LoadRole) -> Self {
        match load {
            LoadRole::Text => Self::Text,
            LoadRole::Rodata => Self::Rodata,
            LoadRole::Data => Self::Data,
        }
    }
}

fn phase(section: &Section, load: Option<LoadRole>) -> Phase {
    let nobits = section.header.kind == SHT_NOBITS;
    if section.header.flags & SHF_TLS != 0 {
        return if nobits { Phase::Tbss } else { Phase::Tdata };
    }
    if nobits {
        return Phase::Bss;
    }
    match load {
        Some(load) => Phase::from_load(load),
        None if section.header.flags & SHF_EXECINSTR != 0 => Phase::Text,
        None if section.header.flags & SHF_WRITE != 0 => Phase::Data,
        None => Phase::Rodata,
    }
}

struct Output {
    origin: SectionId,
    phase: Phase,
    header: SectionHeader,
    members: Vec<Vec<SectionId>>,
}

struct Layout {
    outputs: Vec<Option<Output>>,
    selector_starts: Vec<Vec<u64>>,
    orphans: [Vec<SectionId>; 6],
    strings: Vec<u8>,
    section_count: u16,
    tls_align: u64,
    veneers: Veneers,
}

impl Layout {
    fn prepare(link: &mut Link, index: Option<&Index>) -> Result<Self> {
        let mut layout = Self {
            outputs: (0..link.script.rules.len()).map(|_| None).collect(),
            selector_starts: link
                .script
                .rules
                .iter()
                .map(|rule| {
                    if rule.assignments.is_empty() {
                        Vec::new()
                    } else {
                        vec![0; rule.selectors.len() + 1]
                    }
                })
                .collect(),
            orphans: std::array::from_fn(|_| Vec::new()),
            strings: b"\0.shstrtab\0".to_vec(),
            section_count: 2,
            tls_align: 0,
            veneers: Veneers::new(),
        };
        for (object_id, object) in link.objects.iter_mut().enumerate() {
            for (section_id, section) in object.sections.iter_mut().enumerate().skip(1) {
                if !section.eligible() || !section.live {
                    continue;
                }
                let id = (object_id, section_id);
                if let (Some(_), Some((rule, selector))) = (index, section.output) {
                    let rule = &link.script.rules[rule];
                    if matches!(rule.name.as_slice(), eh_frame::FRAME | eh_frame::HEADER)
                        && selector + 1 != rule.selectors.len()
                    {
                        return Err(object.section_error(
                            &object.sections[section_id],
                            "input would mix with a generated unwind section",
                        ));
                    }
                }
                let result = layout.include(&link.script, id, section);
                if let Err(reason) = result {
                    return Err(object.section_error(&object.sections[section_id], reason));
                }
            }
        }
        let mut previous = Phase::Text;
        let scripted = layout.outputs.len() - link.script.implicit_unwind_outputs;
        for output in layout.outputs[..scripted].iter().flatten() {
            if output.phase < previous {
                let object = &link.objects[output.origin.0];
                return Err(object.section_error(
                    link.section(output.origin),
                    "script outputs must follow load and TLS order",
                ));
            }
            previous = output.phase;
        }
        for (output, rule) in layout.outputs.iter_mut().zip(&link.script.rules) {
            let Some(output) = output else { continue };
            for (members, selector) in output.members.iter_mut().zip(&rule.selectors) {
                if selector.sort_by_init_priority {
                    members.sort_by_key(|&id| init_priority(&link.section(id).name));
                }
            }
        }
        Ok(layout)
    }

    fn name_output(&mut self, name: &[u8]) -> std::result::Result<u32, &'static str> {
        let offset = u32::try_from(self.strings.len())
            .map_err(|_| "section names exceed string table limit")?;
        if u64::from(offset) + name.len() as u64 + 1 > u64::from(u32::MAX) {
            return Err("section names exceed string table limit");
        }
        if self.section_count == SHN_LORESERVE - 1 {
            return Err("executable section count exceeds limit");
        }
        self.strings.extend_from_slice(name);
        self.strings.push(0);
        self.section_count += 1;
        Ok(offset)
    }

    fn include(
        &mut self,
        script: &crate::script::Script,
        id: SectionId,
        section: &mut Section,
    ) -> std::result::Result<(), &'static str> {
        let header = section.header;
        let flags = header.flags;
        let array = matches!(
            header.kind,
            SHT_INIT_ARRAY | SHT_FINI_ARRAY | SHT_PREINIT_ARRAY
        );
        // The linker's own sections, which it gives its data.
        let dynamic = section.replacement_data.is_some()
            && matches!(
                header.kind,
                SHT_DYNAMIC | SHT_DYNSYM | SHT_HASH | SHT_RELA | SHT_STRTAB
            );
        let allowed = SHF_ALLOC
            | SHF_WRITE
            | SHF_EXECINSTR
            | SHF_MERGE
            | SHF_STRINGS
            | SHF_GROUP
            | SHF_TLS
            | SHF_GNU_RETAIN;
        if flags & !allowed != 0
            || !(array
                || matches!(header.kind, SHT_PROGBITS | SHT_NOBITS | SHT_X86_64_UNWIND)
                || dynamic)
            || header.link != 0
            || header.info != 0
            || (header.kind == SHT_NOBITS && flags & SHF_WRITE == 0)
            || flags & (SHF_WRITE | SHF_EXECINSTR) == SHF_WRITE | SHF_EXECINSTR
        {
            return Err("unsupported allocated section");
        }
        if array
            && (header.size % ARRAY_ENTRY_SIZE != 0
                || !matches!(header.entry_size, 0 | ARRAY_ENTRY_SIZE))
        {
            return Err("invalid startup array entry size");
        }
        if flags & (SHF_MERGE | SHF_STRINGS) != 0
            && (header.entry_size == 0 || header.size % header.entry_size != 0)
        {
            return Err("invalid mergeable section entry size");
        }
        let rule = section.output.map(|(rule, _)| &script.rules[rule]);
        let phase = phase(section, rule.map(|rule| rule.load));
        let tls = flags & SHF_TLS != 0;
        let exec = flags & SHF_EXECINSTR != 0;
        if exec != (phase == Phase::Text) || (tls && (flags & SHF_WRITE == 0 || !script.tls)) {
            return Err("section flags conflict with segment assignment");
        }

        let Some((rule_id, selector)) = section.output else {
            section.output_name = self.name_output(&section.name)?;
            self.orphans[phase as usize].push(id);
            if tls {
                self.tls_align = self.tls_align.max(header.alignment.max(1));
            }
            return Ok(());
        };
        let rule = &script.rules[rule_id];
        if rule.load != phase.load() || rule.tls != tls {
            return Err("section kind conflicts with script segment");
        }
        if self.outputs[rule_id].is_none() {
            self.outputs[rule_id] = Some(Output {
                origin: id,
                phase,
                header: SectionHeader {
                    name: self.name_output(&rule.name)?,
                    kind: header.kind,
                    flags: SHF_ALLOC
                        | (flags & (SHF_TLS | SHF_EXECINSTR))
                        | if rule.load == LoadRole::Data {
                            SHF_WRITE
                        } else {
                            0
                        },
                    alignment: rule.align,
                    entry_size: if array {
                        ARRAY_ENTRY_SIZE
                    } else if dynamic {
                        header.entry_size
                    } else {
                        0
                    },
                    ..SectionHeader::default()
                },
                members: (0..rule.selectors.len()).map(|_| Vec::new()).collect(),
            });
        }
        let output = self.outputs[rule_id]
            .as_mut()
            .expect("output has been named");
        if output.header.kind != header.kind {
            return Err("script output mixes section types");
        }
        output.header.alignment = output.header.alignment.max(header.alignment);
        if tls {
            self.tls_align = self.tls_align.max(output.header.alignment.max(1));
        }
        output.members[selector].push(id);
        Ok(())
    }

    fn place_phase(&mut self, link: &mut Link, phase: Phase, cursor: &mut u64) -> Result<()> {
        let base = link.script.base;
        for (rule_index, output) in self.outputs.iter_mut().enumerate() {
            let rule = &link.script.rules[rule_index];
            if output
                .as_ref()
                .map_or_else(|| Phase::from_load(rule.load), |o| o.phase)
                != phase
            {
                continue;
            }
            if rule.advance != 0 {
                place(base, cursor, rule.advance, 0)
                    .ok_or("bld: script location counter alignment overflow")?;
            }
            let starts = &mut self.selector_starts[rule_index];
            let Some(output) = output else {
                starts.fill(base + *cursor);
                continue;
            };
            let offset = place(base, cursor, output.header.alignment, 0).ok_or_else(|| {
                let object = &link.objects[output.origin.0];
                object.section_error(link.section(output.origin), "section layout overflow")
            })?;
            for (index, members) in output.members.iter().enumerate() {
                if let Some(start) = starts.get_mut(index) {
                    *start = base + *cursor;
                }
                for &id in members {
                    place_input(link, id, cursor, &mut self.veneers)?;
                }
            }
            if let Some(end) = starts.last_mut() {
                *end = base + *cursor;
            }
            output.header.offset = offset;
            output.header.address = base + offset;
            output.header.size = *cursor - offset;
        }
        for &id in &self.orphans[phase as usize] {
            place_input(link, id, cursor, &mut self.veneers)?;
        }
        Ok(())
    }

    fn place_tls(&mut self, link: &mut Link, position: &mut u64) -> Result<Option<Tls>> {
        if self.tls_align == 0 {
            return Ok(None);
        }
        let overflow = "bld: TLS layout overflow";
        let base = link.script.base;
        let start = base
            .checked_add(*position)
            .and_then(|address| align_up(address, self.tls_align))
            .ok_or(overflow)?;
        let offset = start - base;
        let mut cursor = offset;
        self.place_phase(link, Phase::Tdata, &mut cursor)?;
        let file_end = cursor;
        if file_end > offset {
            *position = file_end;
        }
        // gABI §7.7: only the TLS template spans the .tbss alignment and size.
        self.place_phase(link, Phase::Tbss, &mut cursor)?;
        let load = Load {
            offset,
            file_end,
            memory_end: cursor,
        };
        let thread_pointer = match link.machine() {
            Machine::Amd64 => {
                let block_size = align_up(cursor - offset, self.tls_align).ok_or(overflow)?;
                start.checked_add(block_size).ok_or(overflow)?
            }
            Machine::Aarch64 => {
                // Breenix's Variant I runtime aligns TP + 16 to place the template
                // after the two reserved words (libbreenix-libc/src/pthread.rs).
                let tcb_size = align_up(16, self.tls_align).ok_or(overflow)?;
                start.checked_sub(tcb_size).ok_or(overflow)?
            }
        };
        Ok(Some(Tls {
            load,
            alignment: self.tls_align,
            thread_pointer,
            address: start,
        }))
    }

    fn place_loads(
        &mut self,
        link: &mut Link,
        eh_frame: bool,
    ) -> Result<([Load; LOAD_COUNT], Option<Tls>)> {
        let base = link.script.base;
        let overflow = "bld: cannot lay out executable";
        let programs = LOAD_COUNT
            + 1
            + usize::from(self.tls_align != 0)
            + usize::from(eh_frame)
            + if link.shared.is_some() {
                SHARED_COUNT
            } else {
                0
            };
        let mut position = (Header::SIZE + programs * ProgramHeader::SIZE) as u64;
        if !link.script.explicit {
            position = align_up(position, PAGE_SIZE).ok_or(overflow)?;
        }
        self.place_phase(link, Phase::Text, &mut position)?;
        let text = Load {
            offset: 0,
            file_end: position,
            memory_end: position,
        };

        let page = |offset| {
            align_up(offset, PAGE_SIZE)
                .filter(|&offset| offset <= u64::MAX - base)
                .ok_or(overflow)
        };
        position = page(position)?;
        let rodata_offset = position;
        self.place_phase(link, Phase::Rodata, &mut position)?;
        let rodata = Load {
            offset: rodata_offset,
            file_end: position,
            memory_end: position,
        };

        position = page(position)?;
        let data_offset = position;
        self.place_phase(link, Phase::Data, &mut position)?;
        let tls = self.place_tls(link, &mut position)?;
        let file_end = position;
        self.place_phase(link, Phase::Bss, &mut position)?;
        let data = Load {
            offset: data_offset,
            file_end,
            memory_end: position,
        };
        Ok(([text, rodata, data], tls))
    }

    /// The alignment of a load is that of its strictest section (gABI §7.1), or a page.
    fn load_alignment(&self, link: &Link, load: LoadRole) -> u64 {
        let phases = [
            Phase::Text,
            Phase::Rodata,
            Phase::Data,
            Phase::Tdata,
            Phase::Tbss,
            Phase::Bss,
        ];
        let orphans = phases
            .into_iter()
            .zip(&self.orphans)
            .filter(|(phase, _)| phase.load() == load)
            .flat_map(|(_, orphans)| orphans)
            .map(|&id| link.section(id).header.alignment);
        self.outputs
            .iter()
            .flatten()
            .filter(|output| output.phase.load() == load)
            .map(|output| output.header.alignment)
            .chain(orphans)
            .fold(PAGE_SIZE, u64::max)
    }

    fn define_script_symbols(&self, link: &mut Link) -> Result<()> {
        let script = &link.script;
        let mut assignments = BTreeMap::new();
        for (assignment, dot) in script
            .assignments
            .iter()
            .map(|assignment| (assignment, 0))
            .chain(
                script
                    .rules
                    .iter()
                    .zip(&self.selector_starts)
                    .flat_map(|(rule, starts)| {
                        rule.assignments
                            .iter()
                            .map(move |(index, assignment)| (assignment, starts[*index]))
                    }),
            )
        {
            if assignments
                .insert(assignment.name.as_slice(), (assignment, dot))
                .is_some()
            {
                return Err(symbol_error(&assignment.name, "duplicate assignment"));
            }
        }
        let mut values = BTreeMap::new();
        for (&name, &(assignment, _)) in &assignments {
            let global = link.globals.get(name);
            if assignment.provide
                && global.is_none_or(|global| global.definition != Definition::Undefined)
            {
                continue;
            }
            if !assignment.provide
                && global.is_some_and(|global| global.definition != Definition::Undefined)
            {
                return Err(symbol_error(name, "also defined by an input"));
            }
            let mut dependency = name;
            let mut pending = BTreeSet::new();
            let value = loop {
                if let Some(&value) = values.get(dependency) {
                    break value;
                }
                if let Some(value) = input_symbol_address(link, dependency)? {
                    break value;
                }
                let (assignment, dot) = assignments
                    .get(dependency)
                    .ok_or_else(|| symbol_error(dependency, "undefined symbol in assignment"))?;
                if !pending.insert(dependency) {
                    return Err(symbol_error(dependency, "cyclic assignment"));
                }
                match &assignment.value {
                    Value::Dot => break *dot,
                    Value::Number(value) => break *value,
                    Value::Symbol(symbol) => dependency = symbol,
                    Value::SizedAddress {
                        sized,
                        addressed,
                        fallback,
                    } => {
                        let output = |name: &[u8]| {
                            script
                                .rules
                                .iter()
                                .position(|rule| rule.name == name)
                                .map(|index| self.outputs[index].as_ref())
                                .ok_or_else(|| symbol_error(name, "unknown output section"))
                        };
                        if output(sized)?.is_none_or(|output| output.header.size == 0) {
                            break *fallback;
                        }
                        break output(addressed)?
                            .ok_or_else(|| {
                                symbol_error(addressed, "output section has no address")
                            })?
                            .header
                            .address;
                    }
                }
            };
            values.extend(pending.into_iter().map(|dependency| (dependency, value)));
        }
        if values.is_empty() {
            return Ok(());
        }
        // These fixed addresses participate in the ordinary relocation path.
        // STV_HIDDEN keeps them out of the exported executable symbol set.
        let definitions: Vec<_> = values
            .into_iter()
            .map(|(name, value)| ObjectSymbol {
                name: name.into(),
                binding: STB_GLOBAL,
                kind: 0,
                other: 2,
                section: SHN_ABS,
                value,
                size: 0,
            })
            .collect();
        let (object, _) =
            link.add_synthetic("bld (linker script symbols)", b"", SectionHeader::default());
        for (index, symbol) in definitions.iter().enumerate() {
            let global = link.globals.entry(symbol.name.clone()).or_default();
            global.definition = Definition::Strong;
            global.origin = (object, index);
        }
        link.objects[object].symbols = definitions;
        Ok(())
    }
}

fn symbol_error(name: &[u8], reason: &str) -> String {
    format!("bld: linker script: {}: {reason}", crate::display(name))
}

fn input_symbol_address(link: &Link, name: &[u8]) -> Result<Option<u64>> {
    let Some(global) = link
        .globals
        .get(name)
        .filter(|g| g.definition != Definition::Undefined)
    else {
        return Ok(None);
    };
    let base = link.script.base;
    let address = if global.definition == Definition::Common {
        link.common
            .map(|id| base + link.section(id).output_offset + global.common_offset)
    } else {
        let (object, index) = global.origin;
        let object = &link.objects[object];
        let symbol = &object.symbols[index];
        if symbol.section == SHN_ABS {
            Some(symbol.value)
        } else {
            object
                .sections
                .get(usize::from(symbol.section))
                .filter(|section| section.live && symbol.value <= section.header.size)
                .map(|section| base + section.output_offset + symbol.value)
        }
    };
    address
        .map(Some)
        .ok_or_else(|| symbol_error(name, "input symbol has no address"))
}

// GNU ld §3.6.4.3: .init_array.N and .fini_array.N use a decimal
// priority. The legacy constructor/destructor spelling stores 65535 - N.
fn init_priority(name: &[u8]) -> u64 {
    let Some(index) = name.iter().rposition(|&byte| byte == b'.') else {
        return u64::MAX;
    };
    let Some(priority) = std::str::from_utf8(&name[index + 1..])
        .ok()
        .and_then(|number| number.parse::<u16>().ok())
    else {
        return u64::MAX;
    };
    match &name[..index] {
        b".init_array" | b".fini_array" => u64::from(priority),
        b".ctors" | b".dtors" => u64::from(u16::MAX - priority),
        _ => u64::MAX,
    }
}

fn place(base: u64, cursor: &mut u64, alignment: u64, size: u64) -> Option<u64> {
    if alignment > IMAGE_BASE || (alignment > 1 && base & (alignment - 1) != 0) {
        return None;
    }
    let address = align_up(base.checked_add(*cursor)?, alignment)?;
    *cursor = address.checked_add(size)? - base;
    Some(address - base)
}

fn place_input(
    link: &mut Link,
    id: SectionId,
    cursor: &mut u64,
    veneers: &mut Veneers,
) -> Result<()> {
    let (object, index) = id;
    let object = &mut link.objects[object];
    let section = &mut object.sections[index];
    if let Some(offset) = place(
        link.script.base,
        cursor,
        section.header.alignment,
        section.header.size,
    ) {
        section.output_offset = offset;
    } else {
        return Err(object.section_error(&object.sections[index], "section layout overflow"));
    }
    if let Some(pool) = veneers.get_mut(&id) {
        let overflow = || object.section_error(&object.sections[index], "veneer layout overflow");
        // An ordinary fallthrough skips the pool. Branch relocations target
        // individual entries following that instruction.
        place(link.script.base, cursor, 4, 4).ok_or_else(overflow)?;
        for offset in pool.values_mut() {
            *offset = place(link.script.base, cursor, 4, VENEER_SIZE).ok_or_else(overflow)?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct Load {
    offset: u64,
    file_end: u64,
    memory_end: u64,
}

impl Load {
    fn header(&self, kind: u32, flags: u32, base: u64, alignment: u64) -> ProgramHeader {
        ProgramHeader {
            kind,
            flags,
            offset: self.offset,
            virtual_address: base + self.offset,
            physical_address: base + self.offset,
            file_size: self.file_end - self.offset,
            memory_size: self.memory_end - self.offset,
            alignment,
        }
    }
}

struct Tls {
    load: Load,
    alignment: u64,
    thread_pointer: u64,
    address: u64,
}

/// The file after its last load: sections that no load has, and the section headers.
pub(crate) struct Tail {
    bytes: Vec<u8>,
    headers: Vec<[u8; SectionHeader::SIZE]>,
    names: Vec<u8>,
}

impl Tail {
    /// The names are last among the headers, and `add` puts a section before them.
    pub(crate) fn next_index(&self) -> u16 {
        self.headers.len() as u16 - 1
    }

    pub(crate) fn add(&mut self, name: &[u8], header: SectionHeader, data: &[u8]) -> Result<()> {
        if self.headers.len() >= usize::from(SHN_LORESERVE) - 1 {
            return Err("bld: executable section count exceeds limit".into());
        }
        let offset = align_up(self.bytes.len() as u64, header.alignment.max(1))
            .ok_or("bld: cannot lay out executable")?;
        self.bytes.resize(offset as usize, 0);
        self.bytes.extend_from_slice(data);
        let header = SectionHeader {
            name: add_string(&mut self.names, name)?,
            offset,
            size: data.len() as u64,
            ..header
        };
        let at = self.headers.len() - 1;
        self.headers.insert(at, header.to_bytes());
        Ok(())
    }

    pub(crate) fn finish(mut self, image: &mut Image) {
        let names = SectionHeader {
            name: 1,
            kind: SHT_STRTAB,
            offset: self.bytes.len() as u64,
            size: self.names.len() as u64,
            alignment: 1,
            ..SectionHeader::default()
        };
        *self.headers.last_mut().expect("the names have a header") = names.to_bytes();
        self.bytes.append(&mut self.names);
        self.bytes.resize((self.bytes.len() + 7) & !7, 0);
        let count = self.headers.len() as u16;
        // ELF gABI Listing 2.1: e_shoff, e_shnum, and e_shstrndx.
        let offset = self.bytes.len() as u64;
        self.bytes[40..48].copy_from_slice(&offset.to_le_bytes());
        self.bytes[60..62].copy_from_slice(&count.to_le_bytes());
        self.bytes[62..64].copy_from_slice(&(count - 1).to_le_bytes());
        self.bytes.extend(self.headers.iter().flatten());
        image.bytes = self.bytes;
    }
}

pub(crate) struct Image {
    layout: Layout,
    loads: [Load; LOAD_COUNT],
    tls: Option<Tls>,
    eh_frame: Option<usize>,
    strings: usize,
    headers: usize,
    indexes: HashMap<SectionId, u16>,
    pub(crate) bytes: Vec<u8>,
}

impl Image {
    pub(crate) fn new(link: &mut Link, index: Option<&Index>) -> Result<Self> {
        let mut layout = Layout::prepare(link, index)?;
        let eh_frame = link
            .script
            .rules
            .iter()
            .zip(&layout.outputs)
            .position(|(rule, output)| rule.eh_frame && output.is_some());
        let overflow = "bld: cannot lay out executable";
        let (loads, tls) = loop {
            let placed = layout.place_loads(link, eh_frame.is_some())?;
            // Adding a pool can move a later source or destination across
            // the branch limit. Each pass reserves only newly needed entries.
            if link.machine() != Machine::Aarch64
                || !link.reserve_aarch64_veneers(&mut layout.veneers)
            {
                break placed;
            }
        };
        layout.define_script_symbols(link)?;
        let file_end = loads[2].file_end;
        let strings = usize::try_from(file_end).map_err(|_| overflow)?;
        let headers = file_end
            .checked_add(layout.strings.len() as u64)
            .and_then(|offset| align_up(offset, 8))
            .and_then(|offset| usize::try_from(offset).ok())
            .ok_or(overflow)?;
        let size = headers
            .checked_add(usize::from(layout.section_count) * SectionHeader::SIZE)
            .ok_or(overflow)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| "bld: cannot allocate executable")?;
        bytes.resize(size, 0);
        for object in &link.objects {
            for section in &object.sections {
                if section.live && section.header.kind != SHT_NOBITS {
                    if let Some(data) = object.data(section) {
                        let offset = section.output_offset as usize;
                        bytes[offset..offset + data.len()].copy_from_slice(data);
                    }
                }
            }
        }
        for (&id, pool) in &layout.veneers {
            let start = *pool.first_key_value().expect("nonempty veneer pool").1 - 4;
            let used = 4 + pool.len() as u64 * VENEER_SIZE;
            let skip = veneer_skip(used)
                .map_err(|reason| link.objects[id.0].section_error(link.section(id), reason))?;
            bytes[start as usize..start as usize + 4].copy_from_slice(&skip);
        }
        // The headers list the script's outputs, and then each section that it does not name.
        let mut indexes = HashMap::new();
        let mut next = 1;
        for output in layout.outputs.iter().flatten() {
            indexes.extend(output.members.iter().flatten().map(|&id| (id, next)));
            next += 1;
        }
        for (object, sections) in link
            .objects
            .iter()
            .map(|object| &object.sections)
            .enumerate()
        {
            for (index, _) in sections
                .iter()
                .enumerate()
                .filter(|(_, s)| s.output_name != 0)
            {
                indexes.insert((object, index), next);
                next += 1;
            }
        }
        Ok(Self {
            indexes,
            layout,
            loads,
            tls,
            eh_frame,
            strings,
            headers,
            bytes,
        })
    }

    /// Where a script's output section is, if the image has it.
    pub(crate) fn output(&self, link: &Link, name: &[u8]) -> Option<SectionHeader> {
        let rule = link
            .script
            .rules
            .iter()
            .position(|rule| rule.name == name)?;
        Some(self.layout.outputs[rule].as_ref()?.header)
    }

    /// PT_DYNAMIC, and the pages that the loader makes read-only once it has written them.
    fn dynamic_headers(&self, link: &Link) -> [ProgramHeader; SHARED_COUNT] {
        let base = link.script.base;
        let part = |offset, end| Load {
            offset,
            file_end: end,
            memory_end: end,
        };
        let dynamic = self
            .output(link, b".dynamic")
            .expect("a shared object has .dynamic");
        let start = self.loads[2].offset;
        let written = [
            &b".dynamic"[..],
            b".data.rel.ro",
            b".init_array",
            b".fini_array",
            b".got",
        ]
        .into_iter()
        .filter_map(|name| self.output(link, name))
        .map(|header| header.offset + header.size)
        .max()
        .unwrap_or(start);
        // The last page counts only if the load covers it.
        let end = align_up(written, PAGE_SIZE)
            .filter(|&end| end <= self.loads[2].file_end)
            .unwrap_or(written & !(PAGE_SIZE - 1));
        [
            part(dynamic.offset, dynamic.offset + dynamic.size).header(
                PT_DYNAMIC,
                PF_R | PF_W,
                base,
                8,
            ),
            part(start, end).header(PT_GNU_RELRO, PF_R, base, 1),
        ]
    }

    /// The index that an input section's output has among the section headers.
    pub(crate) fn section_index(&self, id: SectionId) -> u16 {
        self.indexes.get(&id).copied().unwrap_or(SHN_ABS)
    }

    pub(crate) fn tls_base(&self) -> Option<u64> {
        self.tls.as_ref().map(|tls| tls.address)
    }

    /// Take the parts of the file after the last load, to add sections to them.
    pub(crate) fn tail(&mut self) -> Result<Tail> {
        let headers = self.bytes[self.headers..]
            .as_chunks::<{ SectionHeader::SIZE }>()
            .0
            .to_vec();
        self.bytes.truncate(self.strings);
        Ok(Tail {
            bytes: std::mem::take(&mut self.bytes),
            headers,
            names: std::mem::take(&mut self.layout.strings),
        })
    }

    pub(crate) fn thread_pointer(&self) -> Option<u64> {
        self.tls.as_ref().map(|tls| tls.thread_pointer)
    }

    pub(crate) fn veneer_offset(&self, id: SectionId, relocation: Rela) -> Option<u64> {
        self.layout
            .veneers
            .get(&id)?
            .get(&(relocation.symbol, relocation.addend))
            .copied()
    }

    pub(crate) fn write_headers(&mut self, link: &Link, entry: u64) {
        let base = link.script.base;
        let count = self.layout.section_count;
        let shared = link.shared.is_some();
        let kind = if shared { ET_DYN } else { ET_EXEC };
        let mut header = Header::new(kind, link.machine().elf());
        header.entry = entry;
        header.program_offset = Header::SIZE as u64;
        header.program_count = (LOAD_COUNT
            + 1
            + usize::from(self.tls.is_some())
            + usize::from(self.eh_frame.is_some())
            + if shared { SHARED_COUNT } else { 0 }) as u16;
        header.section_offset = self.headers as u64;
        header.section_count = count;
        header.section_names = count - 1;
        self.bytes[..Header::SIZE].copy_from_slice(&header.to_bytes());

        let programs = self
            .loads
            .iter()
            .zip([
                (PF_R | PF_X, LoadRole::Text),
                (PF_R, LoadRole::Rodata),
                (PF_R | PF_W, LoadRole::Data),
            ])
            .map(|(load, (flags, role))| {
                let alignment = self.layout.load_alignment(link, role);
                load.header(PT_LOAD, flags, base, alignment)
            });
        let tls = self.tls.as_ref().map(|tls| {
            let mut header = tls.load.header(PT_TLS, PF_R, base, tls.alignment);
            if header.file_size == 0 {
                // gABI §§7.1 and 7.7: a congruent offset in the file is enough
                // for an empty template image.
                header.offset = self.loads[2].file_end & !(tls.alignment - 1);
            }
            header
        });
        let eh_frame = self.eh_frame.map(|rule| {
            let section = self.layout.outputs[rule]
                .as_ref()
                .expect("placed index")
                .header;
            let offset = section.offset;
            let end = offset + section.size;
            Load {
                offset,
                file_end: end,
                memory_end: end,
            }
            .header(PT_GNU_EH_FRAME, PF_R, base, section.alignment)
        });
        // LSB Core 5.0 §11.2: p_flags specifies stack permissions.
        let stack = ProgramHeader {
            kind: PT_GNU_STACK,
            flags: PF_R | PF_W,
            ..ProgramHeader::default()
        };
        for (index, header) in programs
            .chain(tls)
            .chain(eh_frame)
            .chain([stack])
            .chain(
                shared
                    .then(|| self.dynamic_headers(link))
                    .into_iter()
                    .flatten(),
            )
            .enumerate()
        {
            let start = Header::SIZE + index * ProgramHeader::SIZE;
            self.bytes[start..start + ProgramHeader::SIZE].copy_from_slice(&header.to_bytes());
        }

        let strings = &self.layout.strings;
        self.bytes[self.strings..self.strings + strings.len()].copy_from_slice(strings);
        let scripted = self
            .layout
            .outputs
            .iter()
            .flatten()
            .map(|output| output.header);
        let orphans = link
            .objects
            .iter()
            .enumerate()
            .flat_map(|(object_id, object)| {
                object
                    .sections
                    .iter()
                    .enumerate()
                    .map(move |(index, section)| ((object_id, index), section))
            })
            .filter(|(_, section)| section.output_name != 0)
            .map(|(id, section)| {
                let size = self
                    .layout
                    .veneers
                    .get(&id)
                    .and_then(|pool| pool.last_key_value())
                    .map_or(section.header.size, |(_, end)| {
                        end + VENEER_SIZE - section.output_offset
                    });
                SectionHeader {
                    name: section.output_name,
                    flags: section.header.flags & !(SHF_GROUP | SHF_GNU_RETAIN),
                    address: base + section.output_offset,
                    offset: section.output_offset,
                    size,
                    ..section.header
                }
            });
        let names = SectionHeader {
            name: 1,
            kind: SHT_STRTAB,
            offset: self.strings as u64,
            size: strings.len() as u64,
            alignment: 1,
            ..SectionHeader::default()
        };
        let mut headers: Vec<_> = scripted.chain(orphans).chain([names]).collect();
        if shared {
            let named = |name| {
                let header = self.output(link, name)?;
                headers.iter().position(|other| other.name == header.name)
            };
            let links = LINKS.map(|(name, linked, info)| (named(name), named(linked), info));
            for (index, linked, info) in links {
                if let (Some(index), Some(linked)) = (index, linked) {
                    headers[index].link = linked as u32 + 1;
                    headers[index].info = info;
                }
            }
        }
        for (index, header) in headers.into_iter().enumerate() {
            let start = self.headers + (index + 1) * SectionHeader::SIZE;
            self.bytes[start..start + SectionHeader::SIZE].copy_from_slice(&header.to_bytes());
        }
    }
}
