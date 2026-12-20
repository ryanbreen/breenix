//! System V ABI, "Object Files" and "Program Loading and Dynamic Linking".
use crate::{Input, Limits, Match};

struct File<'a> {
    input: &'a Input<'a>,
    wide: bool,
    little: bool,
}
impl File<'_> {
    fn number(&self, bytes: &[u8], offset: usize, len: usize) -> Option<u64> {
        let bytes = bytes.get(offset..offset + len)?;
        let join = |n: u64, &b: &u8| n << 8 | u64::from(b);
        Some(if self.little {
            bytes.iter().rev().fold(0, join)
        } else {
            bytes.iter().fold(0, join)
        })
    }
    /// A field at one offset in each class. Without `len`, it has the address size.
    fn field(&self, bytes: &[u8], narrow: usize, wide: usize, len: Option<usize>) -> Option<u64> {
        let (offset, address) = if self.wide { (wide, 8) } else { (narrow, 4) };
        self.number(bytes, offset, len.unwrap_or(address))
    }
    /// The file sets the size of a row, but the fields end within 64 bytes.
    fn table(&self, offset: u64, size: usize, count: usize) -> Vec<Vec<u8>> {
        let start = |i| offset.checked_add(i * size as u64);
        (0..count as u64)
            .map_while(|i| self.input.slice(start(i)?, size.min(64)))
            .collect()
    }
}

/// Table "e_machine" of the gABI, for processors in current use. The wording
/// after the name comes from each processor supplement's e_flags.
fn machine(id: u64, flags: u64) -> String {
    let name = match id {
        0 => "no machine",
        2 => "SPARC",
        3 => "Intel i386",
        4 => "Motorola m68k",
        8 => "MIPS",
        15 => "PA-RISC",
        20 => "PowerPC or cisco 4500",
        21 => "64-bit PowerPC or cisco 7500",
        22 => "IBM S/390",
        40 => "ARM",
        42 => "Renesas SH",
        43 => "SPARC V9",
        50 => "IA-64",
        62 => "x86-64",
        83 => "Atmel AVR 8-bit",
        94 => "Tensilica Xtensa",
        105 => "TI msp430",
        183 => "ARM aarch64",
        189 => "Xilinx MicroBlaze 32-bit RISC",
        224 => "AMD GPU architecture",
        243 => "UCB RISC-V",
        247 => "eBPF",
        258 => "LoongArch",
        _ => return format!("*unknown arch {id:#x}*"),
    };
    let detail = match id {
        // ELF for the Arm Architecture, table "Arm-specific e_flags".
        40 if flags >> 24 != 0 => return format!("{name}, EABI{}", flags >> 24),
        // ELFv2 ABI for Power, section 2.1.1.
        21 if flags & 3 == 0 => " Unspecified or Power ELF V1 ABI,",
        21 if flags & 3 == 1 => " Power ELF V1 ABI,",
        21 if flags & 3 == 2 => " OpenPOWER ELF V2 ABI,",
        // RISC-V ELF psABI, "File Header".
        243 => {
            let mut out = format!("{name},");
            for (bit, words) in [(1, " RVC,"), (8, " RVE,")] {
                if flags & bit != 0 {
                    out.push_str(words);
                }
            }
            let abi = ["soft", "single", "double", "quad"][(flags >> 1 & 3) as usize];
            return format!("{out} {abi}-float ABI,");
        }
        _ => "",
    };
    format!("{name},{detail}")
}

/// Table "EI_OSABI" of the gABI.
fn system(id: u8) -> &'static str {
    match id {
        0 => " (SYSV)",
        1 => " (HP-UX)",
        2 => " (NetBSD)",
        3 => " (GNU/Linux)",
        6 => " (Solaris)",
        8 => " (IRIX)",
        9 => " (FreeBSD)",
        10 => " (Tru64)",
        11 => " (Novell Modesto)",
        12 => " (OpenBSD)",
        13 => " (OpenVMS)",
        14 => " (HP NonStop Kernel)",
        15 => " (AROS Research Operating System)",
        16 => " (FenixOS)",
        17 => " (Nuxi CloudABI)",
        97 => " (ARM)",
        255 => " (embedded)",
        _ => "",
    }
}

pub fn identify(input: &Input, details: bool, limits: &Limits) -> Option<Match> {
    let header = input.slice(0, input.head.len().min(64))?;
    let &[0x7f, b'E', b'L', b'F', class, data, _, abi, ..] = &header[..] else {
        return None;
    };
    let file = File {
        input,
        wide: class == 2,
        little: data == 1,
    };
    // The reference looks for the parts only with more than the header to read.
    let details = details && input.head.len() > if file.wide { 64 } else { 52 };
    let class_name = match class {
        1 => " 32-bit",
        2 => " 64-bit",
        _ => " invalid class",
    };
    let order = match data {
        1 => " LSB",
        2 => " MSB",
        _ => " invalid byte order",
    };
    let mut text = format!("ELF{class_name}{order}").into_bytes();
    let end = |mut text: Vec<u8>, mime| {
        text.extend(system(abi).bytes());
        Some(Match::new(text, mime))
    };
    let known = matches!(class, 1 | 2) && matches!(data, 1 | 2);
    let start = known.then(|| file.number(&header, 16, 2)).flatten();
    let Some(kind) = start else {
        return end(text, "application/octet-stream");
    };
    let (Some(arch), Some(version), Some(phoff), Some(shoff), Some(flags)) = (
        file.number(&header, 18, 2),
        file.number(&header, 20, 4),
        file.field(&header, 28, 32, None),
        file.field(&header, 32, 40, None),
        file.field(&header, 36, 48, Some(4)),
    ) else {
        return end(text, "application/octet-stream");
    };
    let half = |narrow, wide| {
        file.field(&header, narrow, wide, Some(2))
            .map(|n| n as usize)
    };
    let (phentsize, phnum) = (half(42, 54)?, half(44, 56)?);
    let (shentsize, shnum, shstrndx) = (half(46, 58)?, half(48, 60)?, half(50, 62)?);

    let (programs, sections) = match details {
        true => (
            file.table(phoff, phentsize, phnum.min(limits.elf_phnum)),
            file.table(shoff, shentsize, shnum.min(limits.elf_shnum)),
        ),
        false => Default::default(),
    };
    let segments = Segments::read(&file, &programs);
    // A position-independent executable is a shared object with DF_1_PIE.
    let (kind_name, mime) = match kind {
        0 => (" no file type,", "application/octet-stream"),
        1 => (" relocatable,", "application/x-object"),
        2 => (" executable,", "application/x-executable"),
        3 if segments.pie => (" pie executable,", "application/x-pie-executable"),
        3 => (" shared object,", "application/x-sharedlib"),
        4 => (" core file,", "application/x-coredump"),
        0xff00.. => (" processor-specific,", "application/octet-stream"),
        _ => ("", "application/octet-stream"),
    };
    text.extend(format!("{kind_name} {}", machine(arch, flags)).bytes());
    text.extend(match version {
        0 => &b" invalid version"[..],
        1 => b" version 1",
        _ => b"",
    });
    text.extend(system(abi).bytes());
    if !details {
        return Some(Match::new(text, mime));
    }

    // Section headers list each note. A file without any has only segments.
    let mut notes = Notes::new(limits);
    if !notes.read(&file, &sections, SHT_NOTE, (16, 24), (20, 32)) {
        notes.read(&file, &programs, PT_NOTE, (4, 8), (16, 32));
    }
    let cut = notes.cut;
    let notes = notes.build + &notes.system;
    let finish = |mut text: Vec<u8>| {
        if cut {
            text.extend(format!(", too many notes ({})", limits.elf_notes).bytes());
        }
        Some(Match::new(text, mime))
    };

    if kind == 4 {
        if programs
            .iter()
            .any(|row| file.number(row, 0, 4) == Some(PT_NOTE))
        {
            text.extend(b", SVR4-style");
        }
        return finish(text);
    }
    if phnum == 0 && shnum == 0 {
        return Some(Match::new(text, mime));
    }
    if shnum == 0 {
        text.extend(notes.bytes());
    }
    if programs.is_empty() && phnum != 0 {
        text.extend(b", missing program headers");
    } else if kind != 1 && phnum == 0 {
        text.extend(b", no program header");
    } else if kind != 1 {
        text.extend(
            match (segments.dynamic, segments.pie, &segments.interpreter) {
                (true, true, None) => &b", static-pie linked"[..],
                (true, ..) => b", dynamically linked",
                (false, ..) => b", statically linked",
            },
        );
        if let Some(path) = segments.interpreter {
            text.extend(b", interpreter ");
            text.extend(if path.is_empty() {
                b"*empty*"
            } else {
                &path[..]
            });
        }
    }
    if shnum == 0 {
        text.extend(b", no section header");
        return finish(text);
    }
    text.extend(notes.bytes());
    if sections.is_empty() {
        text.extend(b", missing section headers");
        return finish(text);
    }
    if has_debug_info(&file, &sections, shstrndx, limits) {
        text.extend(b", with debug_info");
    }
    // The symbol table is what strip(1) removes.
    let symbols = sections
        .iter()
        .any(|row| file.number(row, 4, 4) == Some(SHT_SYMTAB));
    text.extend(if symbols {
        &b", not stripped"[..]
    } else {
        b", stripped"
    });
    finish(text)
}

const SHT_SYMTAB: u64 = 2;
const SHT_NOTE: u64 = 7;
const PT_DYNAMIC: u64 = 2;
const PT_INTERP: u64 = 3;
const PT_NOTE: u64 = 4;
/// sh_type follows sh_name. p_type is the first field of its header.
fn kind_offset(kind: u64) -> usize {
    if kind == SHT_NOTE {
        4
    } else {
        0
    }
}

#[derive(Default)]
struct Segments {
    dynamic: bool,
    pie: bool,
    interpreter: Option<Vec<u8>>,
}
impl Segments {
    fn read(file: &File, programs: &[Vec<u8>]) -> Self {
        let mut found = Self::default();
        for row in programs {
            let content = |limit: u64| {
                let offset = file.field(row, 4, 8, None)?;
                let size = file.field(row, 16, 32, None)?.min(limit);
                file.input.slice(offset, size as usize)
            };
            match file.number(row, 0, 4) {
                Some(PT_DYNAMIC) => {
                    found.dynamic = true;
                    // DT_FLAGS_1 with DF_1_PIE, from the gABI's dynamic section
                    // and the linker guide that defines the extension.
                    let word = if file.wide { 8 } else { 4 };
                    let table = content(1 << 16).unwrap_or_default();
                    found.pie = table.chunks_exact(2 * word).any(|entry| {
                        file.number(entry, 0, word) == Some(0x6fff_fffb)
                            && file
                                .number(entry, word, word)
                                .is_some_and(|v| v & 0x0800_0000 != 0)
                    });
                }
                Some(PT_INTERP) => {
                    let mut path = content(4096).unwrap_or_default();
                    path.truncate(path.iter().position(|&b| b == 0).unwrap_or(path.len()));
                    found.interpreter = Some(path);
                }
                _ => {}
            }
        }
        found
    }
}

/// What the notes say, and how much more of them may be read.
struct Notes {
    build: String,
    system: String,
    left: usize,
    bytes: u64,
    /// The limit on the number of notes left some out.
    cut: bool,
}
impl Notes {
    fn new(limits: &Limits) -> Self {
        Self {
            build: String::new(),
            system: String::new(),
            left: limits.elf_notes,
            bytes: limits.elf_shsize,
            cut: false,
        }
    }
    /// Read the notes that a table lists, one range at a time. Rows can name the
    /// same range again, so they share `bytes`. Says if there were any.
    fn read(
        &mut self,
        file: &File,
        table: &[Vec<u8>],
        kind: u64,
        offset: (usize, usize),
        size: (usize, usize),
    ) -> bool {
        let mut any = false;
        for row in table {
            if file.number(row, kind_offset(kind), 4) != Some(kind) {
                continue;
            }
            let range = file
                .field(row, offset.0, offset.1, None)
                .zip(file.field(row, size.0, size.1, None));
            let Some((offset, size)) = range.filter(|&(_, size)| size <= self.bytes) else {
                continue;
            };
            if self.left == 0 && size != 0 {
                self.cut = true;
                return true;
            }
            let Some(content) = usize::try_from(size)
                .ok()
                .and_then(|size| file.input.slice(offset, size))
            else {
                continue;
            };
            self.bytes -= size;
            any = true;
            self.describe(file, &content);
            if self.cut {
                break;
            }
        }
        any
    }
    /// gABI "Note Section": three words, a name, and a descriptor, each padded to
    /// four bytes. The GNU types are in the Linux Standard Base, "Vendor Note".
    fn describe(&mut self, file: &File, mut rest: &[u8]) {
        while !rest.is_empty() {
            if self.left == 0 {
                self.cut = true;
                return;
            }
            self.left -= 1;
            let word = |i: usize| file.number(rest, 4 * i, 4).map(|n| n as usize);
            let (Some(name_len), Some(len), Some(kind)) = (word(0), word(1), word(2)) else {
                return;
            };
            let start = 12 + name_len.next_multiple_of(4);
            let (Some(name), Some(content)) =
                (rest.get(12..12 + name_len), rest.get(start..start + len))
            else {
                return;
            };
            match (name, kind) {
                (b"GNU\0", 1) => {
                    let word = |i: usize| file.number(content, 4 * i, 4);
                    if let (Some(os), Some(a), Some(b), Some(c)) =
                        (word(0), word(1), word(2), word(3))
                    {
                        let os = match os {
                            0 => "Linux",
                            1 => "Hurd",
                            2 => "Solaris",
                            3 => "kFreeBSD",
                            _ => "<unknown>",
                        };
                        self.system = format!(", for GNU/{os} {a}.{b}.{c}");
                    }
                }
                (b"GNU\0", 3) if (4..=20).contains(&len) => {
                    let method = match len {
                        8 => "xxHash",
                        16 => "md5/uuid",
                        20 => "sha1",
                        _ => "unknown",
                    };
                    let hex: String = content.iter().map(|b| format!("{b:02x}")).collect();
                    self.build = format!(", BuildID[{method}]={hex}");
                }
                _ => {}
            }
            rest = rest
                .get(start + len.next_multiple_of(4)..)
                .unwrap_or_default();
        }
    }
}

/// DWARF 5 section 7.5: the debugging entries are in `.debug_info`.
fn has_debug_info(file: &File, sections: &[Vec<u8>], names: usize, limits: &Limits) -> bool {
    let table = || {
        let row = sections.get(names)?;
        let offset = file.field(row, 16, 24, None)?;
        let size = file.field(row, 20, 32, None)?;
        if size > limits.elf_shsize {
            return None;
        }
        file.input.slice(offset, usize::try_from(size).ok()?)
    };
    let Some(table) = table() else {
        return false;
    };
    sections.iter().any(|row| {
        file.number(row, 0, 4)
            .and_then(|start| table.get(start as usize..))
            .is_some_and(|name| name.starts_with(b".debug_info\0"))
    })
}

/// Section rows can name the same range, over and over.
#[test]
fn repeated_notes_share_one_budget() {
    use std::cell::Cell;
    const ROWS: usize = 64;
    let size = 1 << 20;
    let mut file = vec![0; size];
    file[..8].copy_from_slice(b"\x7fELF\x02\x01\x01\0");
    let mut put = |at: usize, bytes: &[u8]| file[at..at + bytes.len()].copy_from_slice(bytes);
    put(16, &1u16.to_le_bytes());
    put(18, &62u16.to_le_bytes());
    put(20, &1u32.to_le_bytes());
    put(40, &64u64.to_le_bytes());
    put(58, &64u16.to_le_bytes());
    put(60, &(ROWS as u16 + 1).to_le_bytes());
    for row in 1..=ROWS {
        let at = 64 + 64 * row;
        put(at + 4, &7u32.to_le_bytes());
        put(at + 24, &8192u64.to_le_bytes());
        put(at + 32, &(size as u64 - 8192).to_le_bytes());
    }
    let read = Cell::new(0);
    let read_at = |offset: u64, buffer: &mut [u8]| {
        read.set(read.get() + buffer.len());
        buffer.copy_from_slice(&file[offset as usize..][..buffer.len()]);
        Ok(())
    };
    let input = Input {
        head: &file[..8192],
        size: Some(size as u64),
        read_at: Some(&read_at),
    };
    let check = |elf_notes, elf_shsize| {
        read.set(0);
        let limits = Limits {
            elf_notes,
            elf_shsize,
            ..Limits::default()
        };
        let found = identify(&input, true, &limits).unwrap();
        (
            found.description.ends_with(b"too many notes (0)"),
            read.get(),
        )
    };
    assert_eq!(check(0, 128 << 20), (true, 0));
    let (_, total) = check(usize::MAX, 3 << 20);
    assert!((1..=3 << 20).contains(&total), "{total} bytes were read");
}
