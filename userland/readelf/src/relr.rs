//! ELF64 relative relocations (System V gABI, Relative Relocation Table).
use super::*;

// Keep the encoded words for the entry column. Count the expanded addresses
// without allocating an array for up to 63 locations per word.
pub(super) fn report(e: &Elf, s: &Section, w: &mut dyn Write) -> Result {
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
    write!(w, "\nRelocation section '")?;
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

    // Track the last slot covered. A bitmap advances across every slot,
    // including unset bits. An even word starts a new run.
    let mut base: Option<u64> = None;
    for (index, word) in words.enumerate() {
        write!(w, "{index:04}:  {word:016x} ")?;
        if word & 1 == 0 {
            address(e, w, word)?;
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
            address(e, w, start + u64::from(bits.trailing_zeros()) * 8)?;
            bits &= bits - 1;
            if bits != 0 {
                write!(w, "{:24}", "")?;
            }
        }
    }
    Ok(())
}

fn address(e: &Elf, w: &mut dyn Write, addr: u64) -> Result {
    write!(w, "{addr:016x}  ")?;
    // Section order breaks ties when TLS and ordinary storage overlap.
    for section in &e.sections {
        if section.flags & 2 != 0 && addr >= section.addr && addr - section.addr < section.size {
            w.write_all(section.name)?;
            if addr != section.addr {
                write!(w, " + {:#x}", addr - section.addr)?;
            }
            return writeln!(w);
        }
    }
    writeln!(w, "<no sym>")
}
