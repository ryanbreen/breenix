//! ELF64 little-endian objects, System V gABI chapters 4 and 5.
#![forbid(unsafe_code)]
#[derive(Clone, Debug, Default)]
pub struct Section<'a> {
    pub name: &'a [u8],
    pub kind: u32,
    pub flags: u64,
    pub addr: u64,
    pub offset: u64,
    pub size: u64,
    pub link: u32,
    pub info: u32,
    pub align: u64,
    pub entsize: u64,
    pub data: &'a [u8],
}
#[derive(Clone, Copy)]
pub struct Symbol<'a> {
    pub name: &'a [u8],
    pub value: u64,
    pub size: u64,
    pub info: u8,
    pub other: u8,
    pub shndx: u16,
}
pub struct Program<'a> {
    pub kind: u32,
    pub flags: u32,
    pub offset: u64,
    pub addr: u64,
    pub paddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub align: u64,
    pub data: &'a [u8],
}
pub struct Elf<'a> {
    pub bytes: &'a [u8],
    pub kind: u16,
    pub machine: u16,
    pub entry: u64,
    pub shoff: u64,
    pub phoff: u64,
    pub shstrndx: usize,
    pub sections: Vec<Section<'a>>,
    pub programs: Vec<Program<'a>>,
}
pub mod cli;
pub mod contents;
pub mod debug;
pub mod edit;
pub mod names;
mod tables;
pub mod versions;
pub use tables::*;

type Result<T> = std::result::Result<T, &'static str>;
/// The diagnostic for a file that is not a little-endian ELF64 object.
pub const FORMAT: &str = "file format not recognized";
const BAD: &str = "invalid ELF table";
fn region(b: &[u8], off: u64, len: u64) -> Result<&[u8]> {
    let end = off.checked_add(len).ok_or(BAD)?;
    b.get(off as usize..end as usize).ok_or(BAD)
}
pub fn string(b: &[u8], off: u64) -> Result<&[u8]> {
    let s = b.get(off as usize..).ok_or(BAD)?;
    Ok(&s[..s.iter().position(|x| *x == 0).ok_or(BAD)?])
}
// These readers operate on fixed-size entries after validating the table.
fn half(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes(b[i..i + 2].try_into().unwrap())
}
fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn long(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
impl<'a> Elf<'a> {
    pub fn parse(b: &'a [u8]) -> Result<Self> {
        if b.len() < 64
            || !b.starts_with(b"\x7fELF\x02\x01\x01")
            || word(b, 20) != 1
            || half(b, 52) != 64
        {
            return Err(FORMAT);
        }
        let (shoff, phoff) = (long(b, 40), long(b, 32));
        let mut n = half(b, 60) as u64;
        let mut shstrndx = half(b, 62) as usize;
        let mut np = half(b, 56) as u64;
        if shoff != 0 {
            let first = region(b, shoff, 64)?;
            if n == 0 {
                n = long(first, 32)
            }
            if shstrndx == 65535 {
                shstrndx = word(first, 40) as usize
            }
            if np == 65535 {
                np = word(first, 44) as u64
            }
        }
        if n != 0 && (shoff < 64 || half(b, 58) != 64)
            || np != 0 && (phoff < 64 || half(b, 54) != 56)
        {
            return Err(BAD);
        }
        let mut sections = Vec::new();
        for s in region(b, shoff, n.checked_mul(64).ok_or(BAD)?)?.chunks_exact(64) {
            let (kind, offset, size) = (word(s, 4), long(s, 24), long(s, 32));
            sections.push(Section {
                name: b"",
                kind,
                flags: long(s, 8),
                addr: long(s, 16),
                offset,
                size,
                link: word(s, 40),
                info: word(s, 44),
                align: long(s, 48),
                entsize: long(s, 56),
                data: if matches!(kind, 0 | 8) {
                    &[]
                } else {
                    region(b, offset, size)?
                },
            });
        }
        if shstrndx != 0 {
            let names = sections.get(shstrndx).ok_or(BAD)?.data;
            for (i, s) in sections.iter_mut().enumerate() {
                s.name = string(names, word(b, shoff as usize + i * 64) as u64)?
            }
        }
        let mut programs = Vec::new();
        for p in region(b, phoff, np * 56)?.chunks_exact(56) {
            let (offset, filesz) = (long(p, 8), long(p, 32));
            programs.push(Program {
                kind: word(p, 0),
                flags: word(p, 4),
                offset,
                addr: long(p, 16),
                paddr: long(p, 24),
                filesz,
                memsz: long(p, 40),
                align: long(p, 48),
                // An emptied segment may keep an offset past the end of the file.
                data: if filesz == 0 {
                    &[]
                } else {
                    region(b, offset, filesz)?
                },
            });
        }
        Ok(Self {
            bytes: b,
            kind: half(b, 16),
            machine: half(b, 18),
            entry: long(b, 24),
            shoff,
            phoff,
            shstrndx,
            sections,
            programs,
        })
    }
    pub fn section(&self, name: &[u8]) -> Option<&Section<'a>> {
        self.sections.iter().find(|s| s.name == name)
    }
    pub fn symbols(&self, s: &Section<'a>) -> Result<Vec<Symbol<'a>>> {
        if !matches!(s.kind, 2 | 11) || s.entsize != 24 || !s.size.is_multiple_of(24) {
            return Err(BAD);
        }
        let names = self.sections.get(s.link as usize).ok_or(BAD)?.data;
        read_symbols(s.data, names)
    }
}
fn read_symbols<'a>(data: &[u8], names: &'a [u8]) -> Result<Vec<Symbol<'a>>> {
    data.chunks_exact(24)
        .map(|b| {
            Ok(Symbol {
                name: string(names, word(b, 0) as u64)?,
                info: b[4],
                other: b[5],
                shndx: half(b, 6),
                value: long(b, 8),
                size: long(b, 16),
            })
        })
        .collect()
}

pub fn dynamic_tag(tag: u64) -> &'static str {
    match tag {
        0 => "NULL",
        1 => "NEEDED",
        2 => "PLTRELSZ",
        3 => "PLTGOT",
        4 => "HASH",
        5 => "STRTAB",
        6 => "SYMTAB",
        7 => "RELA",
        8 => "RELASZ",
        9 => "RELAENT",
        10 => "STRSZ",
        11 => "SYMENT",
        12 => "INIT",
        13 => "FINI",
        14 => "SONAME",
        15 => "RPATH",
        16 => "SYMBOLIC",
        17 => "REL",
        18 => "RELSZ",
        19 => "RELENT",
        20 => "PLTREL",
        21 => "DEBUG",
        22 => "TEXTREL",
        23 => "JMPREL",
        24 => "BIND_NOW",
        25 => "INIT_ARRAY",
        26 => "FINI_ARRAY",
        27 => "INIT_ARRAYSZ",
        28 => "FINI_ARRAYSZ",
        29 => "RUNPATH",
        30 => "FLAGS",
        0x6ffffef5 => "GNU_HASH",
        32 => "PREINIT_ARRAY",
        33 => "PREINIT_ARRAYSZ",
        35 => "RELRSZ",
        36 => "RELR",
        37 => "RELRENT",
        0x6ffffff0 => "VERSYM",
        0x6ffffff9 => "RELACOUNT",
        0x6ffffffa => "RELCOUNT",
        0x6ffffffb => "FLAGS_1",
        0x6ffffffc => "VERDEF",
        0x6ffffffd => "VERDEFNUM",
        0x6ffffffe => "VERNEED",
        0x6fffffff => "VERNEEDNUM",
        _ => "UNKNOWN",
    }
}
