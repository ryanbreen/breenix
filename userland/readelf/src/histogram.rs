//! How evenly the dynamic hash tables spread their symbols over the buckets.
use super::*;

pub(super) fn report(e: &Elf, w: &mut dyn Write) -> Result {
    let tables = e.hash_chains().map_err(bad)?;
    for (gnu, chains) in tables {
        let symbols: usize = chains.iter().sum();
        if symbols == 0 {
            continue;
        }
        let buckets = chains.len();
        writeln!(
            w,
            "\nHistogram for {}bucket list length (total of {buckets} bucket{}):\n Length  Number     % of total  Coverage",
            if gnu { "`.gnu.hash' " } else { "" },
            if buckets == 1 { "" } else { "s" }
        )?;
        let mut covered = 0;
        for length in 0..=chains.iter().copied().max().unwrap_or(0) {
            let count = chains.iter().filter(|n| **n == length).count();
            let share = |part: usize, whole: usize| part as f64 * 100.0 / whole as f64;
            write!(
                w,
                "{length:7}  {count:<10} ({:5.1}%)",
                share(count, buckets)
            )?;
            covered += count * length;
            if length > 0 {
                write!(w, "    {:5.1}%", share(covered, symbols))?;
            }
            writeln!(w)?;
        }
    }
    Ok(())
}
