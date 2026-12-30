//! Each relocation that bld accepts, against each kind of symbol, in a program and in a shared
//! object: linked right, or refused with the name. What is right comes from the ELF gABI chapters 4
//! and 5, AMD64 psABI §4.4, and AAELF64 2025Q1 §§5.6 and 5.7. The codes are written out here, and do
//! not come from bobj.
//!
//! Debian 13's ld agrees wherever it and the documents do. It adds the load address to some absolute
//! symbols, and gives a distance from a shared object to a fixed address, which bld refuses.
//!
//! The check loads the output as a loader does, and follows each reference to the address that it
//! gives the program. An import is at IMPORT.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use bobj::elf::{write_rel, Elf, RelSection, RelSymbol, Rela, SectionHeader, PT_LOAD, PT_TLS};

const X86_64: u16 = 62;
const AARCH64: u16 = 183;
const BIAS: u64 = 0x5000_0000;
const IMPORT: u64 = 0x7700_0000_0000;
/// Near the program, so that its calls reach it.
const ABSOLUTE: u64 = 0x4000_1230;
const SHN_ABS: u16 = 0xfff1;
const SHN_COMMON: u16 = 0xfff2;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bld-kinds-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn put(&self, name: &str, bytes: &[u8]) {
        fs::write(self.0.join(name), bytes).unwrap();
    }

    fn link(&self, args: &[&str]) -> Output {
        let _ = fs::remove_file(self.0.join("out"));
        Command::new(env!("CARGO_BIN_EXE_bld"))
            .current_dir(&self.0)
            .args(["-o", "out"])
            .args(args)
            .output()
            .unwrap()
    }

    fn linked(&self, args: &[&str]) -> Vec<u8> {
        let output = self.link(args);
        assert!(output.status.success(), "{args:?}: {}", text(&output));
        fs::read(self.0.join("out")).unwrap()
    }

    fn refused(&self, args: &[&str], reason: &str) {
        let output = self.link(args);
        assert!(!output.status.success(), "{args:?}: linked, not refused");
        assert!(
            text(&output).contains(reason),
            "{args:?}: {}",
            text(&output)
        );
        assert!(!self.0.join("out").exists());
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn rela(offset: u64, kind: u32, symbol: u32, addend: i64) -> Rela {
    Rela {
        offset,
        kind,
        symbol,
        addend,
    }
}

const ALLOC: u64 = 2;
const WRITE: u64 = 1;
const EXEC: u64 = 4;
const TLS: u64 = 0x400;

fn section<'a>(
    name: &'a [u8],
    flags: u64,
    bytes: &'a [u8],
    relocations: &'a [Rela],
) -> RelSection<'a> {
    RelSection {
        name,
        kind: 1,
        flags: ALLOC | flags,
        alignment: 16,
        bytes,
        size: bytes.len() as u64,
        relocations,
    }
}

/// Binding, kind, visibility, section, and value.
type Made = (u8, u8, u8, u16, u64);

fn symbol(name: &[u8], (binding, kind, other, section, value): Made) -> RelSymbol<'_> {
    RelSymbol {
        other,
        name,
        section,
        kind,
        binding,
        value,
        size: 8,
    }
}

const START: Made = (1, 2, 0, 1, 0);

/// The symbols, one for each column of the tables. Section 2 is .data, and section 3 is .tdata.
const SYMBOLS: [(&str, Made); 16] = [
    ("index zero", (0, 0, 0, 0, 0)),
    ("local", (0, 1, 0, 2, 32)),
    ("global", (1, 1, 0, 2, 32)),
    ("hidden", (1, 1, 2, 2, 32)),
    ("protected", (1, 1, 3, 2, 32)),
    ("weak", (2, 1, 0, 2, 32)),
    ("common", (1, 1, 0, SHN_COMMON, 16)),
    ("absolute", (1, 0, 0, SHN_ABS, ABSOLUTE)),
    ("local absolute", (0, 0, 0, SHN_ABS, ABSOLUTE)),
    ("thread-local", (1, 6, 0, 3, 8)),
    ("indirect function", (1, 10, 0, 1, 0)),
    ("undefined", (1, 0, 0, 0, 0)),
    ("undefined weak", (2, 0, 0, 0, 0)),
    ("undefined hidden weak", (2, 0, 2, 0, 0)),
    ("undefined protected weak", (2, 0, 3, 0, 0)),
    ("undefined hidden", (1, 0, 2, 0, 0)),
];

/// How a program uses the field, or the pair of them, at `FIELD` in .text or .data.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Use {
    Data(usize),
    Distance(usize),
    /// x86-64 counts from the end of the field.
    Rip,
    Call,
    Slot,
    Thread,
    Adrp,
    /// The immediate's lowest bit, its width, and its scale.
    Near(u32, u32, u32),
}
use Use::*;

const FIELD: u64 = 16;

/// The relocations, how they are used, and for each symbol what a program and a shared object get:
///
/// - `a`: the symbol's own value, whatever the load address
/// - `m`: an address in the object, which moves with it
/// - `i`: the address in another object
/// - `0`: zero, for a weak reference without a definition
/// - `n`: a call that does nothing (AAELF64 §5.7.7, and Debian's ld for a jump)
/// - `p`: the place itself (AAELF64 §5.6.1)
/// - `t`: the offset from the thread pointer
/// - `-`: refused
type Row = (&'static [u32], Use, i64, &'static str, &'static str);

const REFUSED: &str = "----------------";
const X86_64_ROWS: &[Row] = &[
    (&[1], Data(8), 4, "ammmmmmaa---000-", "ammmmmmaa--ii00-"), // R_X86_64_64
    (&[10], Data(4), 4, "ammmmmmaa---000-", REFUSED),           // R_X86_64_32
    (&[11], Data(4), 4, "ammmmmmaa---000-", REFUSED),           // R_X86_64_32S
    (
        &[24],
        Distance(8),
        4,
        "ammmmmmaa---000-",
        "-mmmmmm---------",
    ), // R_X86_64_PC64
    (&[2], Rip, 4, "ammmmmmaa---000-", "-mmmmmm---------"),     // R_X86_64_PC32
    (&[4], Call, 0, "ammmmmmaa---000-", "-mmmmmm----ii00-"),    // R_X86_64_PLT32
    (&[9], Slot, 0, "-mmmmmmaa---000-", "-mmmmmmaa--ii00-"),    // R_X86_64_GOTPCREL
    (&[41], Slot, 0, "-mmmmmmaa---000-", "-mmmmmmaa--ii00-"),   // R_X86_64_GOTPCRELX
    (&[42], Slot, 0, "-mmmmmmaa---000-", "-mmmmmmaa--ii00-"),   // R_X86_64_REX_GOTPCRELX
    (&[23], Thread, 4, "---------t------", REFUSED),            // R_X86_64_TPOFF32
    (&[18], Thread, 4, "---------t------", REFUSED),            // R_X86_64_TPOFF64
    // General dynamic, local dynamic, and initial exec, which bld has not.
    (&[19], Rip, 0, REFUSED, REFUSED),
    (&[20], Rip, 0, REFUSED, REFUSED),
    (&[22], Rip, 0, REFUSED, REFUSED),
];

const AARCH64_ROWS: &[Row] = &[
    (&[257], Data(8), 4, "ammmmmmaa---000-", "ammmmmmaa--ii00-"), // ABS64
    (&[258], Data(4), 4, "ammmmmmaa---000-", REFUSED),            // ABS32
    (
        &[260],
        Distance(8),
        4,
        "ammmmmmaa---ppp-",
        "-mmmmmm---------",
    ), // PREL64
    (
        &[261],
        Distance(4),
        4,
        "ammmmmmaa---ppp-",
        "-mmmmmm---------",
    ), // PREL32
    // ADR_PREL_PG_HI21 with ADD_ABS_LO12_NC, and with LDST8 to LDST128_ABS_LO12_NC
    (&[275, 277], Adrp, 4, "ammmmmmaa---000-", "-mmmmmm---------"),
    (&[275, 278], Adrp, 4, "ammmmmmaa---000-", "-mmmmmm---------"),
    (&[275, 284], Adrp, 4, "ammmmmmaa---000-", "-mmmmmm---------"),
    (&[275, 285], Adrp, 4, "ammmmmmaa---000-", "-mmmmmm---------"),
    (&[275, 286], Adrp, 8, "ammmmmmaa---000-", "-mmmmmm---------"),
    (&[275, 299], Adrp, 0, "ammmmmmaa---000-", "-mmmmmm---------"),
    // ADR_PREL_LO21, LD_PREL_LO19, CONDBR19, and TSTBR14 do not reach zero from a program.
    (
        &[274],
        Near(0, 21, 0),
        4,
        "-mmmmmmaa---ppp-",
        "-mmmmmm---------",
    ),
    (
        &[273],
        Near(5, 19, 2),
        4,
        "-mmmmmmaa---ppp-",
        "-mmmmmm---------",
    ),
    (
        &[280],
        Near(5, 19, 2),
        4,
        "-mmmmmmaa---ppp-",
        "-mmmmmm---------",
    ),
    (
        &[279],
        Near(5, 14, 2),
        4,
        "-mmmmmmaa---ppp-",
        "-mmmmmm---------",
    ),
    (&[283], Call, 0, "-mmmmmmaa---nnn-", "-mmmmmm----iinn-"), // CALL26
    (&[282], Call, 0, "-mmmmmmaa---nnn-", "-mmmmmm----iinn-"), // JUMP26
    (&[311, 312], Slot, 0, "-mmmmmmaa---000-", "-mmmmmmaa--ii00-"), // ADR_GOT_PAGE, LD64_GOT_LO12_NC
    (&[549, 551], Thread, 4, "---------t------", REFUSED), // TLSLE_ADD_TPREL_HI12, _LO12_NC
    // Traditional and descriptor general dynamic, and initial exec, which bld has not.
    (&[513, 514], Adrp, 0, REFUSED, REFUSED),
    (&[562, 563], Adrp, 0, REFUSED, REFUSED),
    (&[541, 542], Adrp, 0, REFUSED, REFUSED),
];

fn in_text(machine: u16, usage: Use) -> bool {
    !(matches!(usage, Data(_) | Distance(_)) || machine == X86_64 && usage == Thread)
}

fn object(machine: u16, kinds: &[u32], usage: Use, addend: i64, made: Made) -> Vec<u8> {
    let after = i64::from(machine == X86_64 && matches!(usage, Rip | Call | Slot)) * -4;
    let fields: Vec<_> = kinds
        .iter()
        .zip(0..)
        .map(|(&kind, n)| rela(FIELD + 4 * n, kind, 1, addend + after))
        .collect();
    // ADRP and ADD, or a branch: the decoder needs no more of the instructions than their fields.
    let mut code = [0; 32];
    if machine == AARCH64 {
        code[16..20].copy_from_slice(&0x9000_0000u32.to_le_bytes());
    }
    let text = in_text(machine, usage);
    let none = &[][..];
    let sections = [
        section(b".text", EXEC, &code, if text { &fields } else { none }),
        section(b".data", WRITE, &[0; 48], if text { none } else { &fields }),
        section(b".tdata", WRITE | TLS, &[0; 16], none),
    ];
    let zero = made == SYMBOLS[0].1;
    let name = if zero { &b"spare"[..] } else { b"wanted" };
    // A symbol that nothing defines cannot be local.
    let wanted = if zero { (1, 1, 0, 2, 32) } else { made };
    let mut bytes = write_rel(
        machine,
        &sections,
        &[symbol(b"_start", START), symbol(name, wanted)],
    )
    .unwrap();
    if zero {
        let elf = Elf::parse(&bytes).unwrap();
        let tables: Vec<_> = (1..elf.section_count())
            .map(|index| elf.section(index).unwrap())
            .filter(|header| header.kind == 4)
            .collect();
        for table in tables {
            for entry in 0..(table.size / 24) as usize {
                let info = table.offset as usize + entry * 24 + 12; // The symbol's half of r_info.
                bytes[info..info + 4].fill(0);
            }
        }
    }
    bytes
}

/// The output in memory, with the relocations of a loader.
struct Loaded<'a> {
    elf: Elf<'a>,
    bias: u64,
    memory: Vec<(u64, Vec<u8>)>,
}

impl<'a> Loaded<'a> {
    fn new(bytes: &'a [u8], bias: u64) -> Self {
        let elf = Elf::parse(bytes).unwrap();
        let memory = (0..elf.program_count())
            .map(|index| elf.program(index).unwrap())
            .filter(|header| header.kind == PT_LOAD)
            .map(|header| {
                let start = header.offset as usize;
                let mut data = bytes[start..start + header.file_size as usize].to_vec();
                data.resize(header.memory_size as usize, 0);
                (bias + header.virtual_address, data)
            })
            .collect();
        let mut loaded = Self { elf, bias, memory };
        if let Some(table) = loaded.section(b".rela.dyn").map(|(index, _)| index) {
            let relocations = loaded.elf.relocations(table).unwrap();
            for index in 0..relocations.len() {
                let rela = relocations.get(index).unwrap();
                let relative = matches!(rela.kind, 8 | 1027);
                assert!(relative || matches!(rela.kind, 1 | 6 | 257 | 1025));
                assert_eq!(relative, rela.symbol == 0);
                let base = if relative { bias } else { IMPORT };
                let value = base.wrapping_add_signed(rela.addend);
                loaded
                    .at(bias + rela.offset, 8)
                    .copy_from_slice(&value.to_le_bytes());
            }
        }
        loaded
    }

    fn at(&mut self, address: u64, size: usize) -> &mut [u8] {
        let (start, data) = self
            .memory
            .iter_mut()
            .find(|(start, data)| (*start..*start + data.len() as u64).contains(&address))
            .unwrap_or_else(|| panic!("{address:#x} is in no load"));
        let offset = (address - *start) as usize;
        &mut data[offset..offset + size]
    }

    fn read(&mut self, address: u64, size: usize) -> i64 {
        let mut value = [0; 8];
        value[..size].copy_from_slice(self.at(address, size));
        let shift = 64 - 8 * size as u32;
        (i64::from_le_bytes(value) << shift) >> shift
    }

    fn bits(&mut self, address: u64, low: u32, width: u32) -> i64 {
        i64::from(self.read(address, 4) as u32) << (64 - low - width) >> (64 - width)
    }

    fn section(&self, name: &[u8]) -> Option<(usize, SectionHeader)> {
        let index = (1..self.elf.section_count())
            .find(|&index| self.elf.section_name(index).unwrap() == name)?;
        Some((index, self.elf.section(index).unwrap()))
    }

    /// The value of a symbol in .symtab or .dynsym.
    fn symbol(&self, table: &[u8], name: &[u8]) -> Option<bobj::elf::Symbol<'_>> {
        let symbols = self.elf.symbols(self.section(table)?.0).unwrap();
        (1..symbols.len())
            .map(|index| symbols.get(index).unwrap())
            .find(|symbol| symbol.name == name)
    }

    fn adrp(&mut self, at: u64) -> u64 {
        if self.read(at, 4) as u32 & 0xffe0_0000 == 0xd280_0000 {
            assert_eq!(self.bits(at, 5, 16), 0);
            return 0;
        }
        let immediate = self.bits(at, 5, 19) << 2 | self.bits(at, 29, 2) & 3;
        (at & !0xfff).wrapping_add_signed(immediate << 12)
    }

    /// The address that a reference gives the program.
    fn follow(&mut self, machine: u16, kinds: &[u32], usage: Use) -> u64 {
        let home = if in_text(machine, usage) {
            &b".text"[..]
        } else {
            b".data"
        };
        // The object is the only input, so its section starts the output's, after a possible .plt.
        let at = self.bias + self.section(home).unwrap().1.address + FIELD;
        let low = |loaded: &mut Self| loaded.bits(at + 4, 10, 12) as u64 & 0xfff;
        match (usage, machine) {
            (Data(size), _) => self.read(at, size) as u64,
            (Distance(size), _) => at.wrapping_add_signed(self.read(at, size)),
            (Rip, _) => (at + 4).wrapping_add_signed(self.read(at, 4)),
            (Slot, X86_64) => {
                let slot = (at + 4).wrapping_add_signed(self.read(at, 4));
                self.read(slot, 8) as u64
            }
            (Slot, _) => {
                let slot = self.adrp(at) + low(self) * 8;
                self.read(slot, 8) as u64
            }
            (Adrp, _) => {
                let shift = match kinds[1] {
                    284 => 1,
                    285 => 2,
                    286 => 3,
                    299 => 4,
                    _ => 0,
                };
                self.adrp(at) + (low(self) << shift)
            }
            (Near(0, ..), _) => {
                at.wrapping_add_signed(self.bits(at, 5, 19) << 2 | self.bits(at, 29, 2) & 3)
            }
            (Near(first, width, scale), _) => {
                at.wrapping_add_signed(self.bits(at, first, width) << scale)
            }
            (Call, X86_64) => {
                let target = (at + 4).wrapping_add_signed(self.read(at, 4));
                if !self.in_stubs(target) {
                    return target;
                }
                assert_eq!(self.read(target, 2) as u16, 0x25ff); // JMP [RIP + disp32]
                let slot = (target + 6).wrapping_add_signed(self.read(target + 2, 4));
                self.read(slot, 8) as u64
            }
            (Call, _) => {
                let target = at.wrapping_add_signed(self.bits(at, 0, 26) << 2);
                if !self.in_stubs(target) {
                    return target;
                }
                assert_eq!(self.read(target + 8, 4) as u32, 0xd61f_0220); // BR x17
                let slot = self.adrp(target) + (self.bits(target + 4, 10, 12) as u64 & 0xfff) * 8;
                self.read(slot, 8) as u64
            }
            (Thread, X86_64) => self.read(at, if kinds == [18] { 8 } else { 4 }) as u64,
            (Thread, _) => (self.bits(at, 10, 12) as u64 & 0xfff) << 12 | low(self),
        }
    }

    /// A shared object's stubs come after its own code.
    fn in_stubs(&self, address: u64) -> bool {
        let text = self.section(b".text").unwrap().1;
        let start = self.bias + text.address + 32;
        self.bias != 0 && (start..self.bias + text.address + text.size).contains(&address)
    }
}

#[test]
fn each_relocation_and_each_symbol_is_linked_right_or_refused() {
    let scratch = Scratch::new("table");
    let mut wrong = Vec::new();
    for (machine, rows) in [(X86_64, X86_64_ROWS), (AARCH64, AARCH64_ROWS)] {
        for &(kinds, usage, addend, program, shared) in rows {
            for (expected, options, bias) in [
                (program, &["-S", "one.o"][..], 0),
                (shared, &["-shared", "one.o"], BIAS),
            ] {
                assert_eq!(expected.len(), SYMBOLS.len());
                for ((what, made), expected) in SYMBOLS.into_iter().zip(expected.chars()) {
                    let case = format!("{machine} {kinds:?} {what} {}", options[0]);
                    scratch.put("one.o", &object(machine, kinds, usage, addend, made));
                    let output = scratch.link(options);
                    if !output.status.success() {
                        let text = text(&output);
                        // It says where, and what for.
                        let named = made.3 == 0 && made.0 == 0 || text.contains("wanted");
                        if expected != '-' || !named || !text.contains("one.o: .") {
                            wrong.push(format!("{case}: {text}"));
                        }
                        continue;
                    }
                    let bytes = fs::read(scratch.0.join("out")).unwrap();
                    let mut loaded = Loaded::new(&bytes, bias);
                    let home = if in_text(machine, usage) {
                        &b".text"[..]
                    } else {
                        b".data"
                    };
                    let place = bias + loaded.section(home).unwrap().1.address + FIELD;
                    let value = loaded
                        .symbol(b".symtab", b"wanted")
                        .map(|symbol| symbol.value);
                    let right = match expected {
                        'a' if made.3 == SHN_ABS => ABSOLUTE,
                        'a' | '0' => 0,
                        'm' => bias + value.unwrap(),
                        'i' => IMPORT,
                        'p' => place,
                        // Variant II of the TLS ABI has the block before the thread pointer, and
                        // variant I has 16 bytes between them.
                        't' if machine == X86_64 => 8u64.wrapping_sub(16),
                        't' => 16 + 8,
                        'n' => {
                            if loaded.read(place, 4) as u32 != 0xd503_201f {
                                wrong.push(format!("{case}: no NOP"));
                            }
                            continue;
                        }
                        _ => {
                            wrong.push(format!("{case}: linked, not refused"));
                            continue;
                        }
                    }
                    .wrapping_add_signed(addend);
                    let found = loaded.follow(machine, kinds, usage);
                    if found != right {
                        wrong.push(format!("{case}: {found:#x}, not {right:#x}"));
                    }
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn a_shared_object_exports_each_definition_with_its_own_value() {
    let scratch = Scratch::new("exports");
    for machine in [X86_64, AARCH64] {
        // Kind, section, and visibility in .dynsym, or none.
        for (what, made) in SYMBOLS.into_iter().skip(1) {
            scratch.put("one.o", &object(machine, &[0], Data(8), 0, made));
            if what == "indirect function" {
                scratch.refused(&["-shared", "one.o"], "wanted");
                continue;
            }
            let bytes = scratch.linked(&["-shared", "one.o"]);
            let loaded = Loaded::new(&bytes, 0);
            let found = loaded.symbol(b".dynsym", b"wanted");
            let hidden = made.0 == 0 || made.2 == 2 || made.3 == 0;
            assert_eq!(found.is_none(), hidden, "{machine} {what}");
            let Some(found) = found else { continue };
            assert_eq!(
                (found.binding, found.kind, found.other),
                (made.0, made.1, made.2),
                "{what}"
            );
            let home = |section| loaded.elf.section(usize::from(section)).unwrap();
            match what {
                "absolute" => assert_eq!((found.section, found.value), (SHN_ABS, ABSOLUTE)),
                // gABI §5.6: the offset in the template.
                "thread-local" => {
                    assert_eq!(found.value, 8);
                    assert!(home(found.section).flags & TLS != 0);
                }
                _ => {
                    let header = home(found.section);
                    assert!(
                        (header.address..header.address + header.size).contains(&found.value),
                        "{what}"
                    );
                    assert_eq!(
                        found.value,
                        loaded.symbol(b".symtab", b"wanted").unwrap().value
                    );
                }
            }
        }
    }
}

#[test]
fn a_call_goes_to_the_start_of_another_object_s_function() {
    let scratch = Scratch::new("middle");
    for (machine, kind, addend) in [(X86_64, 4, 0), (AARCH64, 283, 4), (AARCH64, 282, 4)] {
        for weak in [1, 2] {
            scratch.put(
                "one.o",
                &object(machine, &[kind], Call, addend + 4, (weak, 0, 0, 0, 0)),
            );
            scratch.refused(
                &["-shared", "one.o"],
                "wanted: call into the middle of a function",
            );
        }
    }
}

/// An object with these symbols, and a call of each undefined one, for both processors.
fn plain(machine: u16, symbols: &[(&[u8], Made)], extra: &[RelSection<'_>]) -> Vec<u8> {
    let (call, addend) = if machine == X86_64 { (4, -4) } else { (283, 0) };
    let calls: Vec<_> = symbols
        .iter()
        .zip(0..)
        .filter(|((_, made), _)| made.3 == 0)
        .map(|(_, n)| rela(u64::from(n) * 4, call, n, addend))
        .collect();
    let mut sections = vec![section(b".text", EXEC, &[0; 64], &calls)];
    sections.extend(extra.iter().map(|section| RelSection { ..*section }));
    let symbols: Vec<_> = symbols
        .iter()
        .map(|&(name, made)| symbol(name, made))
        .collect();
    write_rel(machine, &sections, &symbols).unwrap()
}

fn archive(member: &[u8], name: &str) -> Vec<u8> {
    let mut index = 1u32.to_be_bytes().to_vec();
    let place = 8 + 60 + (8 + name.len() + 1).next_multiple_of(2) as u32;
    index.extend(place.to_be_bytes());
    index.extend(name.as_bytes());
    index.push(0);
    let mut bytes = b"!<arch>\n".to_vec();
    for (name, data) in [("/", &index[..]), ("one.o/", member)] {
        bytes.extend(
            format!(
                "{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
                0,
                0,
                0,
                644,
                data.len()
            )
            .as_bytes(),
        );
        bytes.extend(data);
        bytes.resize(bytes.len().next_multiple_of(2), b'\n');
    }
    bytes
}

/// The names of DT_NEEDED, and whether DT_NULL ends the table.
fn needed(loaded: &Loaded<'_>) -> Vec<String> {
    let (index, _) = loaded.section(b".dynamic").unwrap();
    let tags: Vec<_> = loaded
        .elf
        .section_data(index)
        .unwrap()
        .unwrap()
        .chunks_exact(16)
        .map(|entry| {
            let word = |at: usize| u64::from_le_bytes(entry[at..at + 8].try_into().unwrap());
            (word(0), word(8))
        })
        .collect();
    let end = tags.iter().position(|&(tag, _)| tag == 0);
    assert_eq!(
        end,
        Some(tags.len() - 1),
        "DT_NULL is the last entry, and no other: {tags:x?}"
    );
    let (strings, _) = loaded.section(b".dynstr").unwrap();
    let strings = loaded.elf.section_data(strings).unwrap().unwrap();
    tags.iter()
        .filter(|&&(tag, _)| tag == 1)
        .map(|&(_, at)| {
            let name = strings[at as usize..]
                .split(|&byte| byte == 0)
                .next()
                .unwrap();
            String::from_utf8(name.to_vec()).unwrap()
        })
        .collect()
}

/// GNU ld §2.1: what is first on the command line defines a name, and `--as-needed` looks at what
/// is undefined at that point.
#[test]
fn the_order_of_archives_and_libraries_decides() {
    let scratch = Scratch::new("order");
    let undefined = (1, 0, 0, 0, 0);
    for machine in [X86_64, AARCH64] {
        let function = plain(machine, &[(b"wanted", (1, 2, 0, 1, 0))], &[]);
        scratch.put("function.o", &function);
        scratch.put("lib.a", &archive(&function, "wanted"));
        let library = scratch.linked(&["-shared", "function.o"]);
        scratch.put("lib.so", &library);
        scratch.put("use.o", &plain(machine, &[(b"wanted", undefined)], &[]));
        scratch.put(
            "weak.o",
            &plain(machine, &[(b"wanted", (2, 0, 0, 0, 0))], &[]),
        );
        for (inputs, own, wants) in [
            (&["use.o", "lib.so", "lib.a"][..], false, true),
            (&["use.o", "lib.a", "lib.so"], true, true),
            (&["lib.so", "use.o", "lib.a"], false, true),
            (
                &["use.o", "--start-group", "lib.so", "lib.a", "--end-group"],
                false,
                true,
            ),
            (&["use.o", "lib.so", "function.o"], true, true),
            (&["use.o", "--as-needed", "lib.so", "lib.a"], false, true),
            (&["use.o", "--as-needed", "lib.a", "lib.so"], true, false),
            (&["--as-needed", "lib.so", "use.o", "lib.a"], true, false),
            (&["--as-needed", "lib.so", "use.o"], false, false),
            (&["--as-needed", "weak.o", "lib.so"], false, false),
            (&["weak.o", "lib.so", "lib.a"], false, true),
        ] {
            let bytes = scratch.linked(&[&["-shared"], inputs].concat());
            let loaded = Loaded::new(&bytes, 0);
            let found = loaded.symbol(b".dynsym", b"wanted").unwrap();
            assert_eq!(found.section != 0, own, "{machine} {inputs:?}");
            assert_eq!(
                needed(&loaded).len(),
                usize::from(wants),
                "{machine} {inputs:?}"
            );
        }
        // A library cannot give what must be in the object.
        let hidden = (1, 0, 2, 0, 0);
        scratch.put("use.o", &plain(machine, &[(b"wanted", hidden)], &[]));
        scratch.linked(&["-shared", "use.o", "lib.so", "lib.a"]);
        scratch.refused(&["-shared", "use.o", "lib.so"], "wanted: undefined symbol");
        // Nor is it needed for that, and what comes later finds the archive first.
        let both: [(&[u8], Made); 2] = [(b"wanted", (1, 2, 0, 1, 0)), (b"later", (1, 2, 0, 1, 0))];
        scratch.put("both.o", &plain(machine, &both, &[]));
        let library = scratch.linked(&["-shared", "both.o"]);
        scratch.put("lib.so", &library);
        scratch.put("later.o", &plain(machine, &[(b"later", undefined)], &[]));
        let later = plain(machine, &[(b"later", (1, 2, 0, 1, 0))], &[]);
        scratch.put("later.a", &archive(&later, "later"));
        let bytes = scratch.linked(&[
            "-shared",
            "use.o",
            "--as-needed",
            "lib.so",
            "later.o",
            "lib.a",
            "later.a",
        ]);
        let loaded = Loaded::new(&bytes, 0);
        assert!(needed(&loaded).is_empty(), "{machine}");
        assert!(loaded.symbol(b".dynsym", b"later").unwrap().section != 0);
    }
}

/// `__breenix_got_start` is zero, wherever the object is loaded, if there is no GOT. A call into
/// another object makes one.
#[test]
fn the_start_of_a_got_that_is_not_there_stays_zero() {
    let scratch = Scratch::new("got");
    let undefined = (1, 0, 0, 0, 0);
    for (machine, address, call, addend) in [(X86_64, 1, 4, -4), (AARCH64, 257, 283, 0)] {
        for calls in [false, true] {
            let data = [rela(0, address, 0, 0)];
            let text = [rela(0, call, 1, addend)];
            let symbols = [
                symbol(b"__breenix_got_start", undefined),
                symbol(b"elsewhere", undefined),
            ];
            let count = 1 + usize::from(calls);
            let sections = [
                section(b".text", EXEC, &[0; 64], &text[..count - 1]),
                section(b".data", WRITE, &[0; 8], &data),
            ];
            scratch.put(
                "one.o",
                &write_rel(machine, &sections, &symbols[..count]).unwrap(),
            );
            let bytes = scratch.linked(&["-shared", "one.o"]);
            let mut loaded = Loaded::new(&bytes, BIAS);
            let got = loaded.section(b".got").map(|(_, header)| header.address);
            assert_eq!(got.is_some(), calls, "{machine}");
            let place = BIAS + loaded.section(b".data").unwrap().1.address;
            let found = loaded.read(place, 8) as u64;
            assert_eq!(found, got.map_or(0, |got| BIAS + got), "{machine} {calls}");
        }
    }
}

#[test]
fn the_dynamic_table_has_room_for_each_entry() {
    let scratch = Scratch::new("tags");
    let start = [(&b"_start"[..], START)];
    let pointer = |kind| [rela(0, kind, 0, 0)];
    for (machine, kind) in [(X86_64, 1), (AARCH64, 257)] {
        let pointer = pointer(kind);
        for arrays in [
            &[][..],
            &[&b".init_array"[..]],
            &[b".init_array", b".fini_array"],
        ] {
            let extra: Vec<_> = arrays
                .iter()
                .map(|name| section(name, WRITE, &[0; 8], &pointer))
                .collect();
            scratch.put("one.o", &plain(machine, &start, &extra));
            for names in [&[][..], &["-soname", "one.so.1"]] {
                let bytes = scratch.linked(&[&["-shared", "one.o"], names].concat());
                assert_eq!(needed(&Loaded::new(&bytes, 0)), [""; 0]);
            }
        }
    }
}

/// gABI §7.1: a loader moves an object by a multiple of the largest alignment.
#[test]
fn a_load_has_the_alignment_of_its_strictest_section() {
    let scratch = Scratch::new("alignment");
    for machine in [X86_64, AARCH64] {
        for (flags, own) in [
            (EXEC, &b".text"[..]),
            (0, b".rodata"),
            (WRITE, b".data"),
            (WRITE, b"other"),
        ] {
            let mut strict = section(own, flags, &[1; 8], &[]);
            strict.alignment = 0x1_0000;
            let object = plain(
                machine,
                &[(b"_start", START), (b"strict", (1, 1, 0, 2, 0))],
                &[strict],
            );
            scratch.put("one.o", &object);
            for options in [
                &["one.o"][..],
                &["-shared", "one.o"],
                &["-flavor", "gnu", "one.o"],
            ] {
                let bytes = scratch.linked(options);
                let loaded = Loaded::new(&bytes, 0);
                let at = loaded.symbol(b".symtab", b"strict");
                let mut found = false;
                for index in 0..loaded.elf.program_count() {
                    let header = loaded.elf.program(index).unwrap();
                    if header.kind != PT_LOAD {
                        continue;
                    }
                    assert_eq!(
                        header.virtual_address % header.alignment,
                        header.offset % header.alignment
                    );
                    let writable = header.flags & 2 != 0;
                    let executable = header.flags & 1 != 0;
                    let holds =
                        writable == (flags & WRITE != 0) && executable == (flags & EXEC != 0);
                    assert_eq!(
                        header.alignment,
                        if holds { 0x1_0000 } else { 0x1000 },
                        "{options:?}"
                    );
                    found |= holds;
                }
                assert!(found);
                if let Some(at) = at {
                    assert_eq!(at.value % 0x1_0000, 0);
                }
            }
        }
    }
}

#[test]
fn a_function_for_the_start_or_the_end_is_run_or_refused() {
    let scratch = Scratch::new("startup");
    for (machine, kind) in [(X86_64, 1), (AARCH64, 257)] {
        let pointer = [rela(0, kind, 0, 0)];
        for name in [
            &b".ctors"[..],
            b".dtors",
            b".ctors.00100",
            b".init",
            b".fini",
            b".preinit_array",
        ] {
            let extra = [section(name, WRITE, &[0; 8], &pointer)];
            scratch.put("one.o", &plain(machine, &[(b"_start", START)], &extra));
            let shown = format!("one.o: {}: ", std::str::from_utf8(name).unwrap());
            for options in [
                &["-shared"][..],
                &["-shared", "--gc-sections"],
                &["--gc-sections"],
            ] {
                scratch.refused(&[options, &["one.o"]].concat(), &shown);
            }
            // The program walks the list itself. A shared object does not, whatever the name is for.
            let marked = [(&b"_start"[..], START), (b"list", (1, 1, 0, 2, 0))];
            scratch.put("one.o", &plain(machine, &marked, &extra));
            scratch.linked(&["one.o"]);
            if name.starts_with(b".ctors") || name.starts_with(b".dtors") {
                scratch.refused(&["-shared", "one.o"], &shown);
                scratch.refused(&["-shared", "--gc-sections", "one.o"], &shown);
            }
        }
    }
}

#[test]
fn a_script_is_read_and_is_for_programs() {
    let scratch = Scratch::new("script");
    scratch.put("one.o", &plain(X86_64, &[(b"_start", START)], &[]));
    scratch.put(
        "good.ld",
        include_bytes!("../../../userspace/programs/linker-hosted.ld"),
    );
    scratch.put("bad.ld", b"SECTIONS { nonsense");
    for (script, reason) in [
        ("good.ld", "good.ld: -T cannot be combined with -shared"),
        ("bad.ld", "bad.ld"),
        ("none.ld", "none.ld"),
    ] {
        scratch.refused(&["-shared", "-T", script, "one.o"], reason);
    }
    // rustc names no script for a program with std: the script of such programs is bld's own.
    let own = scratch.linked(&["-flavor", "gnu", "one.o"]);
    assert!(own == scratch.linked(&["-flavor", "gnu", "-T", "good.ld", "one.o"]));
}

#[test]
fn a_version_script_says_what_is_not_there() {
    let scratch = Scratch::new("versions");
    scratch.put("one.o", &plain(X86_64, &[(b"_start", START)], &[]));
    scratch.put("list", b"{ global: _start; gone; local: *; };");
    let args = ["-shared", "one.o", "--version-script=list"];
    scratch.linked(&args);
    scratch.refused(&[&args[..], &["--no-undefined-version"]].concat(), "gone");
    // What the script does not name would stay global.
    scratch.put("list", b"{ global: _start; };");
    scratch.refused(&args, "list: unsupported version script");
    scratch.put("one.o", &plain(X86_64, &[(b"_start@@ONE", START)], &[]));
    scratch.refused(&["-shared", "one.o"], "_start@@ONE: symbol versions");
}

/// rustc's documentation of `-C strip`: metadata of a procedural macro is no symbol.
#[test]
fn a_stripped_shared_object_keeps_the_metadata_of_rustc() {
    let scratch = Scratch::new("strip");
    for machine in [X86_64, AARCH64] {
        let metadata = |name| RelSection {
            flags: 0,
            alignment: 1,
            ..section(name, 0, b"metadata", &[])
        };
        let extra = [metadata(b".rustc"), metadata(b".debug_info")];
        scratch.put("one.o", &plain(machine, &[(b"_start", START)], &extra));
        for (options, debug, symbols) in [
            (&["-shared"][..], true, true),
            (&["-shared", "-S"], false, true),
            (&["-shared", "-s"], false, false),
            (&["-shared", "--strip-all", "-S"], false, false),
        ] {
            let bytes = scratch.linked(&[options, &["one.o"]].concat());
            let loaded = Loaded::new(&bytes, 0);
            let (index, header) = loaded.section(b".rustc").expect("no .rustc");
            assert_eq!(
                loaded.elf.section_data(index).unwrap(),
                Some(&b"metadata"[..])
            );
            assert_eq!(header.flags & ALLOC, 0);
            assert_eq!(
                loaded.section(b".debug_info").is_some(),
                debug,
                "{options:?}"
            );
            assert_eq!(loaded.section(b".symtab").is_some(), symbols, "{options:?}");
            assert!((0..loaded.elf.program_count()).all(|index| loaded
                .elf
                .program(index)
                .unwrap()
                .kind
                != PT_TLS));
        }
    }
}
