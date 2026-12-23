use super::*;
pub struct Relocation<'a> {
    pub offset: u64,
    pub info: u64,
    pub addend: Option<i64>,
    pub symbol: Option<Symbol<'a>>,
    pub kind: &'static str,
}
pub struct Synthetic {
    pub name: Vec<u8>,
    pub value: u64,
    pub shndx: u16,
    pub weak: bool,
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
        let symbols = if s.link == 0 {
            Vec::new()
        } else {
            self.symbols(self.sections.get(s.link as usize).ok_or(BAD)?)?
        };
        self.rows(s.data, n == 24, &symbols)
    }
    /// Read a table of relocations. Those of type RELA carry an addend.
    pub fn rows(
        &self,
        data: &[u8],
        rela: bool,
        symbols: &[Symbol<'a>],
    ) -> Result<Vec<Relocation<'a>>> {
        let n = if rela { 24 } else { 16 };
        if !data.len().is_multiple_of(n) {
            return Err(BAD);
        }
        data.chunks_exact(n)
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
    /// The entries of the procedure linkage table, named after their symbols, as
    /// nm --synthetic and objdump show them.
    pub fn synthetic(&self) -> Result<Vec<Synthetic>> {
        let find = |name: &[u8]| self.sections.iter().position(|s| s.name == name);
        let (Some(table), Some(rows)) = (find(b".plt"), find(b".rela.plt")) else {
            return Ok(vec![]);
        };
        // A file of debugging data keeps the section's name, but not its rows.
        if self.machine != 183 || self.sections[rows].kind != 4 {
            return Ok(vec![]);
        }
        // DT_AARCH64_PAC_PLT adds two instructions to each entry. The reference keeps
        // 16-byte steps for DT_AARCH64_BTI_PLT alone.
        let signed = self.dynamic()?.iter().any(|&(tag, _)| tag == 0x7000_0003);
        let step = if signed { 24 } else { 16 };
        let plt = &self.sections[table];
        let rows = self.relocations(&self.sections[rows])?;
        Ok(rows
            .iter()
            .zip(0u64..)
            .filter_map(|(row, i)| {
                let symbol = row.symbol?;
                Some(Synthetic {
                    name: [symbol.name, b"@plt"].concat(),
                    value: plt.addr.checked_add(32 + step * i)?,
                    shndx: table as u16,
                    weak: symbol.bind() == 2,
                })
            })
            .collect())
    }
    /// The part of the file that is loaded at an address, up to the end of its segment,
    /// and its offset.
    pub fn image(&self, address: u64) -> Option<(u64, &'a [u8])> {
        self.programs.iter().filter(|p| p.kind == 1).find_map(|p| {
            let at = address.checked_sub(p.addr)?;
            let data = p.data.get(usize::try_from(at).ok()?..)?;
            (!data.is_empty()).then_some((p.offset + at, data))
        })
    }
    /// The lengths of the chains of DT_HASH and of DT_GNU_HASH, which is the one marked.
    pub fn hash_chains(&self) -> Result<Vec<(bool, Vec<usize>)>> {
        let entries = self.dynamic()?;
        let mut tables = Vec::new();
        for (tag, address) in entries {
            match tag {
                4 => tables.push((false, self.image(address).and_then(|(_, d)| chains(d)))),
                0x6ffffef5 => {
                    tables.push((true, self.image(address).and_then(|(_, d)| gnu_chains(d))))
                }
                _ => {}
            }
        }
        tables.sort_by_key(|(gnu, _)| *gnu);
        tables
            .into_iter()
            .map(|(gnu, table)| Ok((gnu, table.ok_or("invalid symbol hash table")?.0)))
            .collect()
    }
    /// The symbols that the dynamic linker sees, which need no section headers.
    pub fn dynamic_symbols(&self) -> Result<Option<Vec<Symbol<'a>>>> {
        if let Some(table) = self.sections.iter().find(|s| s.kind == 11) {
            return self.symbols(table).map(Some);
        }
        let entries = self.dynamic()?;
        let find = |tag| {
            let address = entries.iter().find(|e| e.0 == tag)?.1;
            self.image(address).map(|(_, data)| data)
        };
        let Some(table) = find(6) else {
            return Ok(None);
        };
        // Only the hash tables tell how many symbols there are.
        let count = match (find(4), find(0x6ffffef5)) {
            (Some(hash), _) => chains(hash).map(|t| t.1),
            (_, Some(hash)) => gnu_chains(hash).map(|t| t.1),
            _ => return Ok(None),
        };
        let size = count.and_then(|n| n.checked_mul(24)).ok_or(BAD)?;
        read_symbols(table.get(..size).ok_or(BAD)?, self.dynstr(&entries)?).map(Some)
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
/// The chain lengths and the symbol count of a hash table. System V gABI, "Hash Table".
fn chains(data: &[u8]) -> Option<(Vec<usize>, usize)> {
    let at = |i: usize| Some(word(data.get(i * 4..i * 4 + 4)?, 0) as usize);
    let (buckets, symbols) = (at(0)?, at(1)?);
    data.get(..(2 + buckets + symbols).checked_mul(4)?)?;
    let mut lengths = Vec::new();
    for bucket in 0..buckets {
        let (mut index, mut length) = (at(2 + bucket)?, 0);
        while index != 0 {
            length += 1;
            if index >= symbols || length > symbols {
                return None;
            }
            index = at(2 + buckets + index)?;
        }
        lengths.push(length);
    }
    Some((lengths, symbols))
}
/// The same for DT_GNU_HASH: a header of four words, a filter of 64-bit words, the
/// buckets, and the hashes, of which the last in each chain has its low bit set.
fn gnu_chains(data: &[u8]) -> Option<(Vec<usize>, usize)> {
    let at = |i: usize| Some(word(data.get(i.checked_mul(4)?..)?.get(..4)?, 0) as usize);
    let (buckets, first, filter) = (at(0)?, at(1)?, at(2)?);
    let start = 4 + 2 * filter;
    data.get(..(start + buckets).checked_mul(4)?)?;
    let (mut lengths, mut end) = (Vec::new(), first);
    for bucket in 0..buckets {
        let index = at(start + bucket)?;
        let mut length = 0;
        if index != 0 {
            let chain = start + buckets + index.checked_sub(first)?;
            while at(chain + length)? & 1 == 0 {
                length += 1;
            }
            length += 1;
            end = end.max(index + length);
        }
        lengths.push(length);
    }
    Some((lengths, end))
}

// AAELF64 §5.7 and AMD64 psABI §4.4.
fn relocation_name(machine: u16, r: u32) -> &'static str {
    match (machine, r) {
        (183, 256) => "R_AARCH64_NULL",
        (183, 263) => "R_AARCH64_MOVW_UABS_G0",
        (183, 264) => "R_AARCH64_MOVW_UABS_G0_NC",
        (183, 265) => "R_AARCH64_MOVW_UABS_G1",
        (183, 266) => "R_AARCH64_MOVW_UABS_G1_NC",
        (183, 267) => "R_AARCH64_MOVW_UABS_G2",
        (183, 268) => "R_AARCH64_MOVW_UABS_G2_NC",
        (183, 269) => "R_AARCH64_MOVW_UABS_G3",
        (183, 270) => "R_AARCH64_MOVW_SABS_G0",
        (183, 271) => "R_AARCH64_MOVW_SABS_G1",
        (183, 272) => "R_AARCH64_MOVW_SABS_G2",
        (183, 273) => "R_AARCH64_LD_PREL_LO19",
        (183, 274) => "R_AARCH64_ADR_PREL_LO21",
        (183, 276) => "R_AARCH64_ADR_PREL_PG_HI21_NC",
        (183, 287) => "R_AARCH64_MOVW_PREL_G0",
        (183, 288) => "R_AARCH64_MOVW_PREL_G0_NC",
        (183, 289) => "R_AARCH64_MOVW_PREL_G1",
        (183, 290) => "R_AARCH64_MOVW_PREL_G1_NC",
        (183, 291) => "R_AARCH64_MOVW_PREL_G2",
        (183, 292) => "R_AARCH64_MOVW_PREL_G2_NC",
        (183, 293) => "R_AARCH64_MOVW_PREL_G3",
        (183, 300) => "R_AARCH64_MOVW_GOTOFF_G0",
        (183, 301) => "R_AARCH64_MOVW_GOTOFF_G0_NC",
        (183, 302) => "R_AARCH64_MOVW_GOTOFF_G1",
        (183, 303) => "R_AARCH64_MOVW_GOTOFF_G1_NC",
        (183, 304) => "R_AARCH64_MOVW_GOTOFF_G2",
        (183, 305) => "R_AARCH64_MOVW_GOTOFF_G2_NC",
        (183, 306) => "R_AARCH64_MOVW_GOTOFF_G3",
        (183, 307) => "R_AARCH64_GOTREL64",
        (183, 308) => "R_AARCH64_GOTREL32",
        (183, 309) => "R_AARCH64_GOT_LD_PREL19",
        (183, 310) => "R_AARCH64_LD64_GOTOFF_LO15",
        (183, 313) => "R_AARCH64_LD64_GOTPAGE_LO15",
        (183, 512) => "R_AARCH64_TLSGD_ADR_PREL21",
        (183, 513) => "R_AARCH64_TLSGD_ADR_PAGE21",
        (183, 514) => "R_AARCH64_TLSGD_ADD_LO12_NC",
        (183, 515) => "R_AARCH64_TLSGD_MOVW_G1",
        (183, 516) => "R_AARCH64_TLSGD_MOVW_G0_NC",
        (183, 517) => "R_AARCH64_TLSLD_ADR_PREL21",
        (183, 518) => "R_AARCH64_TLSLD_ADR_PAGE21",
        (183, 519) => "R_AARCH64_TLSLD_ADD_LO12_NC",
        (183, 520) => "R_AARCH64_TLSLD_MOVW_G1",
        (183, 521) => "R_AARCH64_TLSLD_MOVW_G0_NC",
        (183, 522) => "R_AARCH64_TLSLD_LD_PREL19",
        (183, 523) => "R_AARCH64_TLSLD_MOVW_DTPREL_G2",
        (183, 524) => "R_AARCH64_TLSLD_MOVW_DTPREL_G1",
        (183, 525) => "R_AARCH64_TLSLD_MOVW_DTPREL_G1_NC",
        (183, 526) => "R_AARCH64_TLSLD_MOVW_DTPREL_G0",
        (183, 527) => "R_AARCH64_TLSLD_MOVW_DTPREL_G0_NC",
        (183, 528) => "R_AARCH64_TLSLD_ADD_DTPREL_HI12",
        (183, 529) => "R_AARCH64_TLSLD_ADD_DTPREL_LO12",
        (183, 530) => "R_AARCH64_TLSLD_ADD_DTPREL_LO12_NC",
        (183, 531) => "R_AARCH64_TLSLD_LDST8_DTPREL_LO12",
        (183, 532) => "R_AARCH64_TLSLD_LDST8_DTPREL_LO12_NC",
        (183, 533) => "R_AARCH64_TLSLD_LDST16_DTPREL_LO12",
        (183, 534) => "R_AARCH64_TLSLD_LDST16_DTPREL_LO12_NC",
        (183, 535) => "R_AARCH64_TLSLD_LDST32_DTPREL_LO12",
        (183, 536) => "R_AARCH64_TLSLD_LDST32_DTPREL_LO12_NC",
        (183, 537) => "R_AARCH64_TLSLD_LDST64_DTPREL_LO12",
        (183, 538) => "R_AARCH64_TLSLD_LDST64_DTPREL_LO12_NC",
        (183, 572) => "R_AARCH64_TLSLD_LDST128_DTPREL_LO12",
        (183, 573) => "R_AARCH64_TLSLD_LDST128_DTPREL_LO12_NC",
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
