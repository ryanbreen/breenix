//! ELF gABI chapters 4 and 5. Read just the section directory, symbol table,
//! and linked strings, even when a member contains large debug sections.
//! Both ELF classes and both byte orders feed the ar(5) big-endian index.
use super::format::{read_table, Member, Source};
use super::{Error, Result};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};

#[derive(Default)]
pub(super) struct Index {
    pub present: bool,
    members: Vec<u32>,
    names: Vec<u8>,
}

trait Input: std::io::Read + Seek {}
impl<T: std::io::Read + Seek> Input for T {}

struct Object<'a> {
    file: &'a mut dyn Input,
    start: u64,
    size: u64,
    little: bool,
    wide: bool,
}
impl Object<'_> {
    fn range(&mut self, off: u64, size: u64) -> Result<Vec<u8>> {
        if off > self.size || size > self.size - off {
            return Err("ELF table exceeds bounds".into());
        }
        self.file.seek(SeekFrom::Start(self.start + off))?;
        read_table(
            self.file,
            usize::try_from(size).map_err(|_| "ELF table too large")?,
        )
    }
    fn num(&self, b: &[u8]) -> u64 {
        if self.little {
            b.iter().rev().fold(0, |v, &c| v << 8 | u64::from(c))
        } else {
            b.iter().fold(0, |v, &c| v << 8 | u64::from(c))
        }
    }
    fn section_size(&self, h: &[u8]) -> u64 {
        self.num(if self.wide { &h[32..40] } else { &h[20..24] })
    }
    fn section(&mut self, h: &[u8]) -> Result<Vec<u8>> {
        let off = if self.wide { &h[24..32] } else { &h[16..20] };
        self.range(self.num(off), self.section_size(h))
    }
}

impl Index {
    pub fn add(&mut self, input: &mut Option<File>, m: &Member, i: usize) -> Result<()> {
        if m.size < 16 {
            return Ok(());
        }
        let mut external;
        let mut inline;
        let (file, start): (&mut dyn Input, u64) = match &m.source {
            Source::Archive(pos) => (input.as_mut().ok_or("missing archive")?, *pos),
            Source::File(path) => {
                external = File::open(path).map_err(|e| Error::file(path, e))?;
                (&mut external, 0)
            }
            Source::Inline(bytes) => {
                inline = std::io::Cursor::new(bytes);
                (&mut inline, 0)
            }
        };
        let mut obj = Object {
            file,
            start,
            size: m.size,
            little: false,
            wide: false,
        };
        let ident = obj.range(0, 16)?;
        if !ident.starts_with(b"\x7fELF")
            || !matches!(ident[4], 1 | 2)
            || !matches!(ident[5], 1 | 2)
        {
            return Ok(());
        }
        obj.wide = ident[4] == 2;
        obj.little = ident[5] == 1;
        // Elf{32,64}_Ehdr: e_shoff, e_shentsize, and e_shnum.
        let (off, n, shsize, symsize, link) = if obj.wide {
            let h = obj.range(0, 64)?;
            if obj.num(&h[58..60]) != 64 {
                return Ok(());
            }
            (obj.num(&h[40..48]), obj.num(&h[60..62]), 64, 24, 40)
        } else {
            let h = obj.range(0, 52)?;
            if obj.num(&h[46..48]) != 40 {
                return Ok(());
            }
            (obj.num(&h[32..36]), obj.num(&h[48..50]), 40, 16, 24)
        };
        self.present = true;
        // ELF gABI ch. 4 stores counts from SHN_LORESERVE up in
        // section[0].sh_size. e_shoff == 0 means no section table.
        let count = if n == 0 && off != 0 {
            let first = obj.range(off, shsize)?;
            obj.section_size(&first)
        } else {
            n
        };
        let size = count
            .checked_mul(shsize)
            .ok_or("ELF section count overflow")?;
        let sections = obj.range(off, size)?;
        let Some(sym) = sections
            .chunks_exact(shsize as usize)
            .find(|h| obj.num(&h[4..8]) == 2)
        else {
            return Ok(());
        };
        let str_index = obj.num(&sym[link..link + 4]);
        let strings = sections
            .chunks_exact(shsize as usize)
            .nth(str_index as usize)
            .ok_or("invalid ELF string table index")?;
        let names = obj.section(strings)?;
        let symbols = obj.section(sym)?;
        if symbols.len() % symsize != 0 {
            return Err("invalid ELF symbol table".into());
        }
        for s in symbols.chunks_exact(symsize).skip(1) {
            let (info, section) = if obj.wide {
                (s[4], &s[6..8])
            } else {
                (s[12], &s[14..16])
            };
            // STB_GLOBAL or STB_WEAK, with a definition (including common).
            if !matches!(info >> 4, 1 | 2) || obj.num(section) == 0 {
                continue;
            }
            let off = obj.num(&s[..4]) as usize;
            let rest = names.get(off..).ok_or("invalid ELF name offset")?;
            let len = rest
                .iter()
                .position(|&b| b == 0)
                .ok_or("unterminated ELF name")?;
            if len == 0 {
                continue;
            }
            // The first indexed member must still have a 32-bit offset.
            if self.size() + 4 + len + 1 > u32::MAX as usize {
                return Err("archive exceeds 32-bit index limit".into());
            }
            self.members.try_reserve(1)?;
            self.names.try_reserve(len + 1)?;
            self.members
                .push(u32::try_from(i).map_err(|_| "too many indexed members")?);
            self.names.extend_from_slice(&rest[..=len]);
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }
    pub fn size(&self) -> usize {
        4 + 4 * self.members.len() + self.names.len().next_multiple_of(2)
    }
    pub fn write(&self, out: &mut File, offsets: &[u32]) -> Result<()> {
        out.write_all(&(self.members.len() as u32).to_be_bytes())?;
        for &i in &self.members {
            out.write_all(&offsets[i as usize].to_be_bytes())?;
        }
        out.write_all(&self.names)?;
        if self.names.len() % 2 != 0 {
            out.write_all(&[0])?;
        }
        Ok(())
    }
}
