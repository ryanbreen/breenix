use super::*;
pub struct Relocation<'a> {
    pub offset: u64,
    pub info: u64,
    pub addend: Option<i64>,
    pub symbol: Option<Symbol<'a>>,
    pub kind: &'static str,
}
impl Section<'_> {
    pub fn visible(&self) -> bool {
        !matches!(self.kind, 0 | 2 | 3 | 4 | 9 | 17 | 18) || self.flags & 2 != 0
    }
}
impl Symbol<'_> {
    pub fn mapping(&self) -> bool {
        matches!(self.name, b"$d" | b"$x" | b"$a" | b"$t")
            || self.name.starts_with(b"$d.")
            || self.name.starts_with(b"$x.")
    }
    pub fn bind(&self) -> u8 {
        self.info >> 4
    }
    pub fn kind(&self) -> u8 {
        self.info & 15
    }
}
impl<'a> Elf<'a> {
    pub fn relocations(&self, s: &Section<'a>) -> Result<Vec<Relocation<'a>>> {
        let n = match s.kind {
            4 => 24,
            9 => 16,
            _ => return Err(BAD),
        };
        if !s.data.len().is_multiple_of(n) {
            return Err(BAD);
        }
        let symbols = if s.link == 0 {
            Vec::new()
        } else {
            self.symbols(self.sections.get(s.link as usize).ok_or(BAD)?)?
        };
        s.data
            .chunks_exact(n)
            .map(|r| {
                let info = long(r, 8);
                let index = (info >> 32) as usize;
                let symbol = if index == 0 {
                    None
                } else {
                    Some(*symbols.get(index).ok_or(BAD)?)
                };
                Ok(Relocation {
                    offset: long(r, 0),
                    info,
                    addend: (n == 24).then(|| long(r, 16) as i64),
                    symbol,
                    kind: relocation_name(self.machine, info as u32),
                })
            })
            .collect()
    }
    // The loader uses PT_DYNAMIC even after all section headers have been removed.
    pub fn dynamic(&self) -> Result<Vec<(u64, u64)>> {
        let Some(data) = self
            .programs
            .iter()
            .find(|p| p.kind == 2)
            .map(|p| p.data)
            .or_else(|| self.sections.iter().find(|s| s.kind == 6).map(|s| s.data))
        else {
            return Ok(vec![]);
        };
        let mut entries = vec![];
        for d in data.chunks_exact(16) {
            let tag = long(d, 0);
            entries.push((tag, long(d, 8)));
            if tag == 0 {
                return Ok(entries);
            }
        }
        Err(BAD)
    }
    pub fn dynstr(&self, entries: &[(u64, u64)]) -> Result<&'a [u8]> {
        let val = |k| entries.iter().find(|e| e.0 == k).map(|e| e.1).ok_or(BAD);
        let addr = val(5)?;
        for p in self.programs.iter().filter(|p| p.kind == 1) {
            if let Some(off) = addr.checked_sub(p.addr) {
                if off < p.filesz {
                    return region(p.data, off, val(10)?);
                }
            }
        }
        self.section(b".dynstr").map(|s| s.data).ok_or(BAD)
    }
    pub fn section_name(&self, index: u16) -> &'a [u8] {
        match index {
            0 => b"*UND*",
            0xfff1 => b"*ABS*",
            0xfff2 => b"*COM*",
            _ => self
                .sections
                .get(index as usize)
                .map_or(b"*unknown*", |s| s.name),
        }
    }
}
// AAELF64 §5.7 and AMD64 psABI §4.4.
fn relocation_name(machine: u16, r: u32) -> &'static str {
    match (machine, r) {
        (183, 0) => "R_AARCH64_NONE",
        (183, 257) => "R_AARCH64_ABS64",
        (183, 258) => "R_AARCH64_ABS32",
        (183, 259) => "R_AARCH64_ABS16",
        (183, 260) => "R_AARCH64_PREL64",
        (183, 261) => "R_AARCH64_PREL32",
        (183, 262) => "R_AARCH64_PREL16",
        (183, 275) => "R_AARCH64_ADR_PREL_PG_HI21",
        (183, 277) => "R_AARCH64_ADD_ABS_LO12_NC",
        (183, 282) => "R_AARCH64_JUMP26",
        (183, 283) => "R_AARCH64_CALL26",
        (183, 286) => "R_AARCH64_LDST64_ABS_LO12_NC",
        (183, 311) => "R_AARCH64_ADR_GOT_PAGE",
        (183, 312) => "R_AARCH64_LD64_GOT_LO12_NC",
        (183, 1024) => "R_AARCH64_COPY",
        (183, 1025) => "R_AARCH64_GLOB_DAT",
        (183, 1026) => "R_AARCH64_JUMP_SLOT",
        (183, 1027) => "R_AARCH64_RELATIVE",
        (183, 1032) => "R_AARCH64_IRELATIVE",
        (62, 0) => "R_X86_64_NONE",
        (62, 1) => "R_X86_64_64",
        (62, 2) => "R_X86_64_PC32",
        (62, 3) => "R_X86_64_GOT32",
        (62, 4) => "R_X86_64_PLT32",
        (62, 5) => "R_X86_64_COPY",
        (62, 6) => "R_X86_64_GLOB_DAT",
        (62, 7) => "R_X86_64_JUMP_SLOT",
        (62, 8) => "R_X86_64_RELATIVE",
        (62, 9) => "R_X86_64_GOTPCREL",
        (62, 10) => "R_X86_64_32",
        (62, 11) => "R_X86_64_32S",
        (62, 37) => "R_X86_64_IRELATIVE",
        (62, 41) => "R_X86_64_GOTPCRELX",
        (62, 42) => "R_X86_64_REX_GOTPCRELX",
        _ => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_rela_requires_zero_symbol_without_link() {
        let elf = Elf {
            bytes: &[],
            kind: 2,
            machine: 183,
            entry: 0,
            shoff: 0,
            phoff: 0,
            shstrndx: 0,
            sections: vec![Section::default()],
            programs: vec![],
        };
        let mut row = [0; 24];
        row[8..12].copy_from_slice(&1032u32.to_le_bytes());
        let section = Section {
            kind: 4,
            data: &row,
            ..Section::default()
        };
        let rows = elf.relocations(&section).unwrap();
        assert_eq!(rows[0].kind, "R_AARCH64_IRELATIVE");
        assert!(rows[0].symbol.is_none());
        row[12] = 1;
        assert!(elf
            .relocations(&Section {
                kind: 4,
                data: &row,
                ..Section::default()
            })
            .is_err());
    }
}
