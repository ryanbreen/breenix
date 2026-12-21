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
        (183, 278) => "R_AARCH64_LDST8_ABS_LO12_NC",
        (183, 279) => "R_AARCH64_TSTBR14",
        (183, 280) => "R_AARCH64_CONDBR19",
        (183, 284) => "R_AARCH64_LDST16_ABS_LO12_NC",
        (183, 285) => "R_AARCH64_LDST32_ABS_LO12_NC",
        (183, 299) => "R_AARCH64_LDST128_ABS_LO12_NC",
        (183, 539) => "R_AARCH64_TLSIE_MOVW_GOTTPREL_G1",
        (183, 540) => "R_AARCH64_TLSIE_MOVW_GOTTPREL_G0_NC",
        (183, 541) => "R_AARCH64_TLSIE_ADR_GOTTPREL_PAGE21",
        (183, 542) => "R_AARCH64_TLSIE_LD64_GOTTPREL_LO12_NC",
        (183, 543) => "R_AARCH64_TLSIE_LD_GOTTPREL_PREL19",
        (183, 544) => "R_AARCH64_TLSLE_MOVW_TPREL_G2",
        (183, 545) => "R_AARCH64_TLSLE_MOVW_TPREL_G1",
        (183, 546) => "R_AARCH64_TLSLE_MOVW_TPREL_G1_NC",
        (183, 547) => "R_AARCH64_TLSLE_MOVW_TPREL_G0",
        (183, 548) => "R_AARCH64_TLSLE_MOVW_TPREL_G0_NC",
        (183, 549) => "R_AARCH64_TLSLE_ADD_TPREL_HI12",
        (183, 550) => "R_AARCH64_TLSLE_ADD_TPREL_LO12",
        (183, 551) => "R_AARCH64_TLSLE_ADD_TPREL_LO12_NC",
        (183, 552) => "R_AARCH64_TLSLE_LDST8_TPREL_LO12",
        (183, 553) => "R_AARCH64_TLSLE_LDST8_TPREL_LO12_NC",
        (183, 554) => "R_AARCH64_TLSLE_LDST16_TPREL_LO12",
        (183, 555) => "R_AARCH64_TLSLE_LDST16_TPREL_LO12_NC",
        (183, 556) => "R_AARCH64_TLSLE_LDST32_TPREL_LO12",
        (183, 557) => "R_AARCH64_TLSLE_LDST32_TPREL_LO12_NC",
        (183, 558) => "R_AARCH64_TLSLE_LDST64_TPREL_LO12",
        (183, 559) => "R_AARCH64_TLSLE_LDST64_TPREL_LO12_NC",
        (183, 570) => "R_AARCH64_TLSLE_LDST128_TPREL_LO12",
        (183, 571) => "R_AARCH64_TLSLE_LDST128_TPREL_LO12_NC",
        (183, 560) => "R_AARCH64_TLSDESC_LD_PREL19",
        (183, 561) => "R_AARCH64_TLSDESC_ADR_PREL21",
        (183, 562) => "R_AARCH64_TLSDESC_ADR_PAGE21",
        (183, 563) => "R_AARCH64_TLSDESC_LD64_LO12",
        (183, 564) => "R_AARCH64_TLSDESC_ADD_LO12",
        (183, 565) => "R_AARCH64_TLSDESC_OFF_G1",
        (183, 566) => "R_AARCH64_TLSDESC_OFF_G0_NC",
        (183, 567) => "R_AARCH64_TLSDESC_LDR",
        (183, 568) => "R_AARCH64_TLSDESC_ADD",
        (183, 569) => "R_AARCH64_TLSDESC_CALL",
        (183, 1028) => "R_AARCH64_TLS_DTPMOD64",
        (183, 1029) => "R_AARCH64_TLS_DTPREL64",
        (183, 1030) => "R_AARCH64_TLS_TPREL64",
        (183, 1031) => "R_AARCH64_TLSDESC",
        (62, 16) => "R_X86_64_DTPMOD64",
        (62, 17) => "R_X86_64_DTPOFF64",
        (62, 18) => "R_X86_64_TPOFF64",
        (62, 19) => "R_X86_64_TLSGD",
        (62, 20) => "R_X86_64_TLSLD",
        (62, 21) => "R_X86_64_DTPOFF32",
        (62, 22) => "R_X86_64_GOTTPOFF",
        (62, 23) => "R_X86_64_TPOFF32",
        (62, 24) => "R_X86_64_PC64",
        (62, 25) => "R_X86_64_GOTOFF64",
        (62, 26) => "R_X86_64_GOTPC32",
        (62, 32) => "R_X86_64_SIZE32",
        (62, 33) => "R_X86_64_SIZE64",
        (62, 34) => "R_X86_64_GOTPC32_TLSDESC",
        (62, 35) => "R_X86_64_TLSDESC_CALL",
        (62, 36) => "R_X86_64_TLSDESC",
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
    #[test]
    fn tls_and_load_relocations() {
        assert_eq!(relocation_name(183, 549), "R_AARCH64_TLSLE_ADD_TPREL_HI12");
        assert_eq!(relocation_name(183, 285), "R_AARCH64_LDST32_ABS_LO12_NC");
        assert_eq!(relocation_name(62, 36), "R_X86_64_TLSDESC");
    }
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
