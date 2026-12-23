//! ELF64 relative relocations (System V gABI, Relative Relocation Table).
use super::*;
use bu_elf::Symbol;

// Keep the encoded words for the entry column. Count the expanded addresses
// without allocating an array for up to 63 locations per word.
pub(super) fn report(v: &View, s: &Section, w: &mut dyn Write) -> Result {
    let e = v.e;
    if s.entsize != 8 || !s.data.len().is_multiple_of(8) {
        return Err(bad("invalid RELR entry size"));
    }
    let words = s
        .data
        .chunks_exact(8)
        .map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    let entries = words.len();
    let locations: u64 = words
        .clone()
        .map(|v| {
            if v & 1 == 0 {
                1
            } else {
                u64::from((v >> 1).count_ones())
            }
        })
        .sum();
    v.title(w, "Relocation section", "relocation section")?;
    w.write_all(s.name)?;
    writeln!(
        w,
        "' at offset {:#x} contains {entries} {} {locations} location{}:",
        s.offset,
        if entries == 1 {
            "entry which relocates"
        } else {
            "entries which relocate"
        },
        if locations == 1 { "" } else { "s" }
    )?;
    writeln!(
        w,
        "Index: Entry            Address           Symbolic Address"
    )?;

    let mut symbols = match e.sections.iter().find(|s| s.kind == 2) {
        Some(table) => e.symbols(table).map_err(bad)?,
        None => Vec::new(),
    };
    symbols.retain(|s| !s.name.is_empty() && !s.mapping() && !matches!(s.info & 15, 3 | 4 | 6));
    symbols.sort_unstable_by_key(|s| (s.shndx, s.value));

    // Track the last slot covered. A bitmap advances by 63 slots,
    // including unset bits. An even word starts a new run.
    let mut base: Option<u64> = None;
    for (index, word) in words.enumerate() {
        write!(w, "{index:04}:  {word:016x} ")?;
        if word & 1 == 0 {
            address(e, &symbols, w, word)?;
            base = Some(word);
            continue;
        }
        let start = base.ok_or_else(|| bad("RELR bitmap before address"))?;
        base = Some(
            start
                .checked_add(63 * 8)
                .ok_or_else(|| bad("RELR address overflow"))?,
        );
        let mut bits = word & !1;
        while bits != 0 {
            address(e, &symbols, w, start + u64::from(bits.trailing_zeros()) * 8)?;
            bits &= bits - 1;
            if bits != 0 {
                write!(w, "{:24}", "")?;
            }
        }
    }
    Ok(())
}

fn address(e: &Elf, symbols: &[Symbol], w: &mut dyn Write, addr: u64) -> Result {
    write!(w, "{addr:016x}  ")?;
    // Section order breaks ties when TLS and ordinary storage overlap.
    for (index, section) in e.sections.iter().enumerate() {
        if section.flags & 2 != 0 && addr >= section.addr && addr - section.addr < section.size {
            let end = symbols.partition_point(|s| (usize::from(s.shndx), s.value) <= (index, addr));
            let (name, base) = match symbols[..end].last() {
                Some(s) if usize::from(s.shndx) == index && s.value >= section.addr => {
                    (s.name, s.value)
                }
                _ => (section.name, section.addr),
            };
            w.write_all(name)?;
            if addr != base {
                write!(w, " + {:#x}", addr - base)?;
            }
            return writeln!(w);
        }
    }
    writeln!(w, "<no sym>")
}
